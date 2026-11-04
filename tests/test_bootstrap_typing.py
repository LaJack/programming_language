import subprocess
import tempfile
import unittest
from pathlib import Path

from jack.compiler_driver import CompilationOptions, CompilerDriver
from tests.bootstrap_artifacts import artifacts
from tests.bootstrap_type_projection import (
    bootstrap_expression_types, stage0_expression_types,
    bootstrap_signatures, stage0_signatures,
    bootstrap_signature_contracts, stage0_project_signature_contracts,
    bootstrap_declaration_targets, stage0_declaration_targets,
    bootstrap_contextual_conversions, stage0_contextual_conversions,
)


ROOT = Path(__file__).resolve().parents[1]


class BootstrapTypingTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temporary = tempfile.TemporaryDirectory()
        cls.directory = Path(cls.temporary.name)
        cls.executable = artifacts.executable().output_path

    @classmethod
    def tearDownClass(cls):
        cls.temporary.cleanup()

    def run_source(self, source, *options):
        with tempfile.TemporaryDirectory(dir=self.directory) as directory:
            entry = Path(directory) / "entry.jack"
            entry.write_text(source)
            return subprocess.run(
                [str(self.executable), *options, str(entry)],
                capture_output=True, text=True, timeout=30,
            )

    def test_declaration_only_project_is_complete(self):
        result = self.run_source(
            "module app; struct Point { i32 x; i32 y; }",
            "--check-types",
        )
        self.assertEqual((0, "", ""), (result.returncode, result.stdout, result.stderr))

    def test_signatures_match_independent_source_projection(self):
        source = ("module app; struct Fault { i32 code; } "
                  "struct Record { i32 value; i32 read(&in self) { return self.value; } } "
                  "unsafe i32 read(?*in i32 pointer, &out i32 result) raises Fault { "
                  "result = 1; return 0; } "
                  "void consume(move Record value, &in u8[] bytes) {}")
        entry = self.directory / "signature.jack"
        entry.write_text(source)
        result = subprocess.run(
            [str(self.executable), "--dump", "types", "--diagnostic-format", "stable", str(entry)],
            capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(0, result.returncode, result.stderr)
        self.assertEqual(stage0_signatures(entry), bootstrap_signatures(result.stdout))

    def test_interface_receivers_have_contextual_self_types(self):
        result = self.run_source("module app; interface Reader { i32 read(&in self); }",
                                 "--dump", "types", "--diagnostic-format", "stable")
        self.assertEqual(0, result.returncode, result.stderr)
        parameters = [row.split("\t") for row in result.stdout.splitlines()
                      if row.startswith("parameter\t")]
        self.assertEqual(1, len(parameters))
        self.assertEqual("known", parameters[0][3])
        self.assertEqual("in", parameters[0][5])
        self.assertIn("\tself\t", result.stdout)

    def test_implementation_self_resolves_to_its_concrete_target(self):
        source = ("module app; interface Reader { i32 read(&in self); } "
                  "struct Record { i32 value; } Record implements Reader { "
                  "i32 read(&in self) { return self.value; } "
                  "}")
        result = self.run_source(source, "--dump", "types", "--diagnostic-format", "stable")
        # Conformance to Reader is a later phase; the body itself is fully checked.
        self.assertEqual(3, result.returncode, result.stderr)
        self.assertEqual(["interface_obligation"], [
            row.split("\t")[4] for row in result.stdout.splitlines() if row.startswith("pending\t")])
        for body, code in (("return true;", "type.incompatible-return"),
                           ("return self.missing;", "type.missing-member"),
                           ("self.value = 1; return self.value;", "type.invalid-assignment-target")):
            with self.subTest(body=body):
                result = self.run_source(source.replace("return self.value;", body),
                                         "--check-types", "--diagnostic-format", "stable")
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn(code, result.stderr)
        result = self.run_source("module app; interface Equal { "
            "bool equals(&in self, &in Self other); } struct Record { i32 value; } "
            "Record implements Equal { bool equals(&in self, &in Self other) { "
            "return self.value == other.value; } }",
            "--check-types", "--diagnostic-format", "stable")
        self.assertEqual((3, "deferred\tinterface_obligation\t1\n"), (result.returncode, result.stderr))

    def test_entry_point_rules_apply_only_to_the_entry_module(self):
        with tempfile.TemporaryDirectory(dir=self.directory) as directory:
            root = Path(directory)
            (root / "helper.jack").write_text("module helper; void main() { } print(1);")
            entry = root / "app.jack"
            entry.write_text("module app; import helper; i32 main(&in str[] arguments) { return 0; }")
            result = subprocess.run(
                [str(self.executable), "--check-types", "--diagnostic-format", "stable", str(entry)],
                capture_output=True, text=True, timeout=30,
            )
            self.assertEqual((0, ""), (result.returncode, result.stderr))
            entry.write_text("module app; import helper; void main() { }")
            result = subprocess.run(
                [str(self.executable), "--check-types", "--diagnostic-format", "stable", str(entry)],
                capture_output=True, text=True, timeout=30,
            )
            self.assertEqual(1, result.returncode, result.stderr)
            self.assertEqual(["type.invalid-entry-point"], [
                row.split("\t")[3] for row in result.stderr.splitlines() if row.startswith("diagnostic\t")])

    def test_implementation_self_substitutes_generic_target_arguments(self):
        result = self.run_source("module app; interface Reader { i32 read(&in self); } "
            "struct Box(comptime type T) { T item; i32 value; } "
            "Box(comptime type U) implements Reader { i32 read(&in self) { return self.value; } }",
            "--check-types", "--diagnostic-format", "stable")
        self.assertEqual(3, result.returncode, result.stderr)
        self.assertNotIn("diagnostic\t", result.stderr)
        result = self.run_source("module app; interface Reader { i32 read(&in self); } "
            "struct Box(comptime type T) { T value; } "
            "Box(comptime type T) implements Reader { "
            "i32 read(&in self) { bool invalid = 42; return self.value; } }",
            "--check-types", "--diagnostic-format", "stable")
        self.assertEqual(1, result.returncode, result.stderr)
        self.assertIn("type.incompatible-initializer", result.stderr)

    def test_implementation_self_is_not_a_valid_recursive_target(self):
        result = self.run_source("module app; interface Reader { i32 read(&in self); } "
            "Self implements Reader { i32 read(&in self) { return 0; } }",
            "--check-types", "--diagnostic-format", "stable")
        self.assertEqual(1, result.returncode, result.stderr)
        self.assertIn("type.invalid-implementation-target", result.stderr)

    def test_invalid_implementation_targets_are_not_deferred(self):
        for target, code in (("Box(i32)", "type.invalid-implementation-target"),
                             ("void", "type.invalid-implementation-target"),
                             ("Box(comptime usize N)", "type.generic-category"),
                             ("Box(type T)", "parse.expected-token")):
            with self.subTest(target=target):
                result = self.run_source("module app; interface Marker {} "
                    "struct Box(comptime type T) { T value; } " + target + " implements Marker {}",
                    "--check-types", "--diagnostic-format", "stable")
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn(code, result.stderr)

    def test_bare_generic_implementation_targets_require_parameters(self):
        for target in ("Box", "Choice"):
            with self.subTest(target=target):
                result = self.run_source("module app; interface Marker {} "
                    "struct Box(comptime type T) { T item; } "
                    "union Choice(comptime type T) { item(move T value); } "
                    + target + " implements Marker {}",
                    "--check-types", "--diagnostic-format", "stable")
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn("type.generic-arity", result.stderr)

    def test_stored_types_require_complete_generic_applications(self):
        prefix = ("module app; struct Box(comptime type T) { T item; } "
                  "struct Holder(comptime type T) { T item; } ")
        for declaration in (
            "void check(&in Box value) {}",
            "void check() { Box value; }",
            "Box check() { while (true) {} }",
            "struct Record { &in Box value; }",
            "void check(&in Box[2] values) {}",
            "void check(&in Box[] values) {}",
            "unsafe void check(*in Box value) {}",
            "void check(&in Holder(Box) value) {}",
            "void check(&in MaybeUninit value) {}",
        ):
            with self.subTest(declaration=declaration):
                result = self.run_source(prefix + declaration,
                    "--check-types", "--diagnostic-format", "stable")
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn("type.generic-arity", result.stderr)
        result = self.run_source(prefix +
            "void check(&in Holder(Box(i32)) value) { i32 result = value.item.item; }",
            "--check-types", "--diagnostic-format", "stable")
        self.assertEqual(3, result.returncode, result.stderr)
        self.assertNotIn("diagnostic\t", result.stderr)

    def test_error_types_require_complete_generic_applications(self):
        prefix = "module app; struct Fault(comptime type T) { T value; } "
        for declaration in ("void fail() raises Fault {}",
                            "void check() { try {} catch Fault {} }"):
            with self.subTest(declaration=declaration):
                result = self.run_source(prefix + declaration,
                    "--check-types", "--diagnostic-format", "stable")
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn("type.generic-arity", result.stderr)

    def test_implementation_signatures_match_independent_projection(self):
        source = ("module app; interface Reader { &in Self identity(&in self); } "
                  "struct Box(comptime type T) { T item; } "
                  "Box(comptime type U) implements Reader { "
                  "&in Self identity(&in self) { return &in self; } }")
        entry = self.directory / "implementation-signatures.jack"
        entry.write_text(source)
        expected = stage0_signatures(entry)
        result = subprocess.run(
            [str(self.executable), "--dump", "types", "--diagnostic-format", "stable", str(entry)],
            capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(3, result.returncode, result.stderr)
        self.assertEqual(expected, bootstrap_signatures(result.stdout))

    def test_substituted_values_keep_their_parameter_types(self):
        # Literal arguments are converted to their parameter types, as in stage 0, so
        # u8 and usize instantiations of `N + N` stay distinct terms.
        def assigned_types(source):
            result = self.run_source(source, "--dump", "types", "--diagnostic-format", "stable")
            target = source.index("a.items =")
            value = source.index("b.items", target)
            rows = [row.split("\t") for row in result.stdout.splitlines()]
            types = {(int(row[3]), int(row[4])): row[8] for row in rows
                     if row[0] == "typed" and row[7] != "type"}
            pending = {(int(row[2]), int(row[3]), row[5]) for row in rows if row[0] == "pending"}
            return (types[(target, target + 7)], types[(value, value + 7)],
                    (value, value + 7, "assignment") in pending)
        mixed = ("module app; struct A(comptime u8 N) { i32[N + N] items; } "
                 "struct B(comptime usize N) { i32[N + N] items; } "
                 "void f(&inout A(100) a, &in B(100) b) { a.items = b.items; }")
        target, value, pending = assigned_types(mixed)
        self.assertNotEqual(target, value)
        self.assertTrue(pending)
        same = ("module app; struct A(comptime u8 N) { i32[N + N] items; } "
                "void f(&inout A(100) a, &in A(100) b) { a.items = b.items; }")
        target, value, pending = assigned_types(same)
        self.assertEqual(target, value)
        self.assertFalse(pending)

    def test_obligations_link_to_the_terms_they_wait_for(self):
        source = ("module app; struct A(comptime u8 N) { i32[N + N] items; } "
                  "void f(&in A(100) a, &in A(200) b) { "
                  "&in i32[200] x = &in a.items; &in i32[200] y = &in b.items; }")
        result = self.run_source(source, "--dump", "types", "--diagnostic-format", "stable")
        self.assertEqual(3, result.returncode, result.stderr)
        rows = [row.split("\t") for row in result.stdout.splitlines()]
        terms = {row[1]: row[2:] for row in rows if row[0] == "term"}
        pending = {(int(row[2]), int(row[3]), row[5]): row[6:] for row in rows if row[0] == "pending"}
        def initializer(value):
            start = source.index(value)
            return pending[(start, start + len(value), "initializer")]
        first, second = initializer("&in a.items"), initializer("&in b.items")
        # Each instantiation waits for its own substituted extent, not the template syntax.
        self.assertEqual("term", first[0])
        self.assertEqual("term", second[0])
        self.assertNotEqual(first[1], second[1])
        for link in (first, second):
            shape = terms[link[1]]
            self.assertEqual(["binary", "+"], shape[:2])
            operand = terms[shape[2]]
            self.assertEqual("integer", operand[0])
        self.assertEqual(["100", "200"], [terms[terms[link[1]][2]][1] for link in (first, second)])
        declared = [link for (start, end, kind), link in pending.items() if kind == "declaration"]
        self.assertEqual([["term", declared[0][1]]], declared)
        self.assertEqual("binding", terms[terms[declared[0][1]][2]][0])

    def test_bound_literals_give_concrete_extents(self):
        # A literal bound to a comptime parameter, bare or converted to its type, is a
        # literal of that type, so substituted extents are concrete. Explicit
        # conversions written in types stay structural, as in stage 0.
        take = "module app; void take(comptime usize N, &in i32[N] values) { } "
        for source, expected in (
            ("module app; struct S(comptime usize N) { i32[N] items; } "
             "void f(&in S(3) s) { &in i32[4] x = &in s.items; }", "type.incompatible-initializer"),
            ("module app; struct V(comptime type T, comptime T value) { T[value] items; } "
             "void f(&in V(usize, 3) v) { &in usize[4] x = &in v.items; }", "type.incompatible-initializer"),
            (take + "void f() { i32[4] a; take(usize(3), a); }", "type.incompatible-argument"),
            (take + "void f() { i32[4] a; take(3, a); }", "type.incompatible-argument"),
            (take + "void f() { i32[3] a; take(usize(3), a); }", None),
            (take + "void f() { i32[3] a; take(3, a); }", None),
        ):
            with self.subTest(source=source):
                result = self.run_source(source, "--check-types", "--diagnostic-format", "stable")
                if expected is None:
                    self.assertNotIn("diagnostic\t", result.stderr)
                else:
                    self.assertEqual(1, result.returncode, result.stderr)
                    self.assertIn(expected, result.stderr)

    def test_symbolic_signatures_match_independent_source_projection(self):
        source = ("module app; struct Box(comptime type T) { T value; "
                  "&in T get(&in self) { return &in self.value; } } "
                  "T identity(comptime type T, T value) { return value; } "
                  "Box(T) wrap(comptime type T, move Box(T) value) { return value; }")
        entry = self.directory / "symbolic-signatures.jack"
        entry.write_text(source)
        result = subprocess.run(
            [str(self.executable), "--dump", "types", "--diagnostic-format", "stable", str(entry)],
            capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(3, result.returncode, result.stderr)
        self.assertEqual(stage0_signatures(entry), bootstrap_signatures(result.stdout))

    def test_bootstrap_signature_contracts_match_original_sources(self):
        entry = ROOT / "selfhost/bootstrap/main.jack"
        roots = (ROOT / "selfhost", ROOT / "jack")
        expected = stage0_project_signature_contracts(entry, roots)
        result = subprocess.run(
            [str(self.executable), "--dump", "types", "--diagnostic-format", "stable",
             "--module-root", str(roots[0]), "--module-root", str(roots[1]), str(entry)],
            capture_output=True, text=True, timeout=60,
        )
        self.assertEqual(3, result.returncode, result.stderr)
        self.assertNotIn("diagnostic\t", result.stderr)
        self.assertGreater(len(expected), 500)
        self.assertEqual(expected, bootstrap_signature_contracts(result.stdout))

    def test_bootstrap_graph_required_result_coverage(self):
        import sys
        import time
        from jack import ast_nodes as ast
        from jack.module_loader import load_source_graph
        from jack.parser import parse
        from tests.bootstrap_type_coverage import (
            assert_complete_type_classification, assert_type_coverage,
        )

        assert_complete_type_classification(ROOT / "selfhost/bootstrap/syntax.jack")
        roots = (ROOT / "selfhost", ROOT / "jack")
        entry = ROOT / "selfhost/bootstrap/main.jack"
        graph = load_source_graph(entry, search_roots=list(roots))
        typed = subprocess.run([str(self.executable), "--dump", "types",
                                "--diagnostic-format", "stable",
                                "--module-root", str(roots[0]), "--module-root", str(roots[1]),
                                str(entry)], capture_output=True, text=True, timeout=180)
        self.assertEqual(3, typed.returncode, typed.stderr)
        self.assertNotIn("diagnostic\t", typed.stderr)
        for name, module in graph.modules.items():
            started = time.perf_counter()
            with self.subTest(module=name):
                syntax = subprocess.run([str(self.executable), "--dump", "syntax", str(module.path)],
                                        capture_output=True, text=True, timeout=120)
                self.assertEqual(0, syntax.returncode, syntax.stderr)
                namespaces = {item.alias for item in parse(module.path.read_text())
                              if isinstance(item, ast.ImportDeclaration) and item.alias}
                assert_type_coverage(module.path, syntax.stdout, typed.stdout,
                                     namespace_names=namespaces)
            print(f"type coverage {name}: {time.perf_counter() - started:.2f}s",
                  file=sys.stderr, flush=True)

    def test_effective_calls_record_substituted_parameters_and_errors(self):
        result = self.run_source("module app; struct Fault {} "
            "T identity(comptime type T, T value) raises Fault { return value; } "
            "i32 check() raises Fault { return identity(i32, 7); }",
            "--dump", "types", "--diagnostic-format", "stable")
        self.assertEqual(3, result.returncode, result.stderr)
        records = [row.split("\t") for row in result.stdout.splitlines()]
        self.assertEqual(1, sum(row[0] == "call" for row in records))
        self.assertEqual(2, sum(row[0] == "call-parameter" for row in records))
        self.assertEqual(1, sum(row[0] == "call-error" for row in records))

    def test_plain_parameters_and_copies_reject_resource_types(self):
        prefix = "module app; struct Resource { i32 value; deinit(move self) {} } "
        for body in ("void consume(Resource value) {}",
                     "void copy() { Resource first = Resource { value = 1 }; Resource second = first; }"):
            with self.subTest(body=body):
                result = self.run_source(prefix + body, "--check-types", "--diagnostic-format", "stable")
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn("type.non-copyable", result.stderr)
        result = self.run_source(prefix + "void consume(move Resource value) {}", "--check-types")
        self.assertEqual(0, result.returncode, result.stderr)

    def test_union_payload_contracts_are_validated_at_declaration(self):
        for source, code in (
            ("union Choice { item(&in i32 value); }", "type.invalid-variant-payload"),
            ("union Choice { item(comptime i32 value); }", "type.invalid-variant-payload"),
            ("struct Resource { deinit(move self) {} } union Choice { item(Resource value); }", "type.non-copyable"),
        ):
            with self.subTest(source=source):
                result = self.run_source("module app; " + source, "--check-types", "--diagnostic-format", "stable")
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn(code, result.stderr)
        result = self.run_source("module app; union Choice(comptime type T) { item(move T value); } "
                                 "Choice(void) invalid;", "--check-types", "--diagnostic-format", "stable")
        self.assertEqual(1, result.returncode, result.stderr)
        self.assertIn("type.invalid-storage", result.stderr)

    def test_invalid_match_bindings_retain_the_scrutinee_cause(self):
        result = self.run_source("module app; i32 check() { return match (&in missing) { .item(value) => value, }; }",
                                 "--dump", "types", "--diagnostic-format", "stable")
        self.assertEqual(1, result.returncode, result.stderr)
        self.assertIn("resolve.unknown-name", result.stderr)
        self.assertNotIn("\tdependent_match\t", result.stdout)

    def test_analyzed_host_reads_writes_and_failing_externs_never_execute(self):
        output = self.directory / "must-not-be-created.txt"
        for operation in (f'create("{output}")',
                          f'open_read("{self.directory / "does-not-exist.txt"}")'):
            with self.subTest(operation=operation):
                result = self.run_source(
                    f"module app; import std.io; comptime File file = {operation};",
                    "--check-types", "--diagnostic-format", "stable", "--module-root", str(ROOT / "jack"),
                )
                self.assertEqual(3, result.returncode, result.stderr)
                self.assertNotIn("diagnostic\t", result.stderr)
                self.assertFalse(output.exists())
        result = self.run_source('module app; extern "c" void abort(); comptime abort();',
                                 "--check-types", "--diagnostic-format", "stable")
        self.assertEqual(3, result.returncode, result.stderr)
        self.assertNotIn("diagnostic\t", result.stderr)

    def test_assignment_through_a_borrow_copies_the_referent_not_the_borrow(self):
        result = self.run_source("module app; void store(&inout i32 slot, i32 value) { slot = value; }",
                                 "--check-types", "--diagnostic-format", "stable")
        self.assertEqual(0, result.returncode, result.stderr)

    def test_write_only_projection_cannot_be_read(self):
        for expression in ("value.field", "value.field + 1"):
            with self.subTest(expression=expression):
                result = self.run_source("module app; struct Record { i32 field; } "
                    f"i32 read(&out Record value) {{ return {expression}; }}",
                    "--check-types", "--diagnostic-format", "stable")
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn("type.unreadable-value", result.stderr)

    def test_generic_arguments_have_the_declared_category(self):
        for source in ("struct Box(comptime type T) { T value; } Box(1) wrong;",
                       "struct Buffer(comptime usize N) { i32[N] values; } Buffer(i32) wrong;"):
            with self.subTest(source=source):
                result = self.run_source("module app; " + source, "--check-types", "--diagnostic-format", "stable")
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn("type.generic-category", result.stderr)

    def test_constraints_require_interfaces(self):
        result = self.run_source("module app; struct NotAnInterface {} "
                                 "void accept(comptime type T: NotAnInterface) {}",
                                 "--check-types", "--diagnostic-format", "stable")
        self.assertEqual(1, result.returncode, result.stderr)
        self.assertIn("type.invalid-constraint", result.stderr)

    def test_direct_type_aliases_resolve_without_executing_generators(self):
        result = self.run_source("module app; comptime type Integer = i32; Integer value = 1;",
                                 "--check-types", "--diagnostic-format", "stable")
        self.assertEqual(0, result.returncode, result.stderr)
        result = self.run_source("module app; comptime str[1] names; comptime names[0] = \"only\"; "
                                 "comptime type Choice = Union(names[..]); void f() { Choice value; }",
                                 "--check-types", "--diagnostic-format", "stable")
        self.assertEqual(3, result.returncode, result.stderr)
        self.assertNotIn("diagnostic\t", result.stderr)

    def test_fallthrough_refinement_excludes_terminating_branches(self):
        for body in (
            "if (pointer == null) { return 0; } return *pointer;",
            "{ if (pointer == null) { return 0; } } return *pointer;",
            "if (pointer == null) { return 0; } else {} return *pointer;",
        ):
            with self.subTest(body=body):
                result = self.run_source("module app; unsafe i32 read(?*in i32 pointer) { " + body + " }",
                                         "--check-types", "--diagnostic-format", "stable")
                self.assertEqual(0, result.returncode, result.stderr)

    def test_unreachable_catch_does_not_create_function_fallthrough(self):
        result = self.run_source("module app; struct Fault {} "
                                 "i32 check() { try { return 1; } catch Fault {} }",
                                 "--check-types", "--diagnostic-format", "stable")
        self.assertEqual(0, result.returncode, result.stderr)

    def test_invalid_destructor_and_move_borrow_contracts(self):
        for source, code in (
            ("struct Resource { deinit(&init self) {} }", "type.invalid-receiver"),
            ("struct Resource { deinit(move self, i32 extra) {} }", "type.invalid-destructor"),
            ("void consume(move &in i32 value) {}", "type.invalid-parameter-contract"),
        ):
            with self.subTest(source=source):
                result = self.run_source("module app; " + source,
                                         "--check-types", "--diagnostic-format", "stable")
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn(code, result.stderr)

    def test_substituted_plain_parameters_require_copyable_arguments(self):
        prefix = "module app; struct Resource { deinit(move self) {} } "
        for declaration, body in (
            ("void accept(comptime type T, T value) {}", "accept(Resource, value);"),
            ("struct Box(comptime type T) { init(&init self, T value) {} }",
             "Box(Resource) box(value);"),
            ("union Choice(comptime type T) { item(T value); }",
             "Choice(Resource) choice = Choice(Resource).item(value);"),
        ):
            with self.subTest(declaration=declaration):
                result = self.run_source(prefix + declaration +
                    " void check() { Resource value; " + body + " }",
                    "--check-types", "--diagnostic-format", "stable")
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn("type.non-copyable", result.stderr)

    def test_substituted_move_and_borrow_contracts_do_not_require_copyability(self):
        prefix = "module app; struct Resource { deinit(move self) {} } "
        for contract in ("move T", "&in T", "&out T", "&inout T"):
            with self.subTest(contract=contract):
                result = self.run_source(prefix +
                    f"void accept(comptime type T, {contract} value) {{}} "
                    "void check() { Resource value; accept(Resource, value); }",
                    "--check-types", "--diagnostic-format", "stable")
                self.assertIn(result.returncode, (0, 3), result.stderr)
                self.assertNotIn("diagnostic\t", result.stderr)
        for declaration, body in (
            ("struct Box(comptime type T) { init(&init self, move T value) {} }",
             "Box(Resource) box(value);"),
            ("union Choice(comptime type T) { item(move T value); }",
             "Choice(Resource) choice = Choice(Resource).item(value);"),
        ):
            with self.subTest(declaration=declaration):
                result = self.run_source(prefix + declaration +
                    " void check() { Resource value; " + body + " }",
                    "--check-types", "--diagnostic-format", "stable")
                self.assertIn(result.returncode, (0, 3), result.stderr)
                self.assertNotIn("diagnostic\t", result.stderr)

    def test_destructors_cannot_be_called_explicitly(self):
        result = self.run_source("module app; struct Resource { deinit(move self) {} } "
            "void check() { Resource value; value.deinit(); }",
            "--check-types", "--diagnostic-format", "stable")
        self.assertEqual(1, result.returncode, result.stderr)
        self.assertIn("type.explicit-destructor-call", result.stderr)

    def test_same_named_fields_and_methods_have_distinct_lookup_contexts(self):
        result = self.run_source("module app; struct Counter { usize capacity; "
                                 "usize capacity(&in self) { return self.capacity; } } "
                                 "usize read(&in Counter value) { return value.capacity(); }",
                                 "--check-types", "--diagnostic-format", "stable")
        self.assertEqual(0, result.returncode, result.stderr)

    def test_constructor_contracts_and_explicit_errors(self):
        prefix = ("module app; struct Fault {} struct Counter { i32 count; "
                  "init(&init self, i32 count) raises Fault { self.count = count; } } ")
        for statement, clause, status, code in (
            ("Counter value(1);", "raises Fault", 0, None),
            ("Counter value(1);", "", 1, "type.unhandled-error"),
            ("Counter value(true);", "raises Fault", 1, "type.incompatible-argument"),
            ("Counter value(1, 2);", "raises Fault", 1, "type.call-arity"),
        ):
            with self.subTest(statement=statement, clause=clause):
                result = self.run_source(prefix + f"void check() {clause} {{ {statement} }}",
                                         "--check-types", "--diagnostic-format", "stable")
                self.assertEqual(status, result.returncode, result.stderr)
                if code:
                    self.assertIn(code, result.stderr)

    def test_concrete_views_preserve_field_modes(self):
        prefix = ("module app; struct Counter { i32 count; } "
                  "view Window { inout i32 count; } "
                  "void update(&inout Window value) { value.count = 3; } ")
        result = self.run_source(prefix + "void check(&inout Counter value) { update(value); }",
                                 "--check-types", "--diagnostic-format", "stable")
        self.assertEqual(0, result.returncode, result.stderr)
        for source in ("view Window { in i32 count; } void update(&inout Window value) { value.count = 3; }",
                       "struct Counter { bool count; } view Window { inout i32 count; } "
                       "void update(&inout Window value) {} void check(&inout Counter value) { update(value); }"):
            with self.subTest(source=source):
                result = self.run_source("module app; " + source,
                                         "--check-types", "--diagnostic-format", "stable")
                self.assertEqual(1, result.returncode, result.stderr)

    def test_handled_inner_errors_do_not_reach_outer_catches(self):
        result = self.run_source("module app; struct Fault {} void fail() raises Fault { raise Fault {}; } "
            "i32 check() { try { try { fail(); } catch Fault {} return 1; } catch Fault {} }",
            "--check-types", "--diagnostic-format", "stable")
        self.assertEqual(0, result.returncode, result.stderr)

    def test_invalid_error_payloads_are_rejected_without_execution(self):
        for fields in ("str message;", "&in i32 value;", "deinit(move self) {}"):
            with self.subTest(fields=fields):
                result = self.run_source(f"module app; struct Fault {{ {fields} }} void check() raises Fault {{}}",
                                         "--check-types", "--diagnostic-format", "stable")
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn("type.invalid-error-payload", result.stderr)

    def test_readonly_scalar_assignment_and_non_callable_values_are_errors(self):
        for source, code in (("void check(&in i32 value) { value = 2; }", "type.invalid-assignment-target"),
                             ("void check() { i32 value = 1; value(); }", "type.invalid-call"),
                             ("void check() { bool value = -true; }", "type.invalid-unary-operator"),
                             ("void consume(move i32 value) {} void check() { i32 value = 1; consume(move value); }", "type.explicit-move-argument")):
            with self.subTest(source=source):
                result = self.run_source("module app; " + source,
                                         "--check-types", "--diagnostic-format", "stable")
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn(code, result.stderr)

    def test_runtime_values_exclude_types_callables_and_unprintable_aggregates(self):
        for body, code in (("i32 value = i32;", "type.not-a-value"),
                           ("i32 value = function;", "type.not-a-value"),
                           ("print(i32);", "type.not-a-value"),
                           ("print(Point { x = 1 });", "type.not-printable")):
            with self.subTest(body=body):
                result = self.run_source(
                    "module app; struct Point { i32 x; } i32 function() { return 1; } "
                    "void check() { " + body + " }",
                    "--check-types", "--diagnostic-format", "stable",
                )
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn(code, result.stderr)

    def test_instantiated_layouts_substitute_fields_before_cycle_detection(self):
        for declarations, status, code in (
            ("struct Box(comptime type T) { T value; } struct Root { Box(Box(i32)) value; }", 3, None),
            ("struct Box(comptime type T) { T value; } struct Root { Box(Root) value; }", 1, "type.infinite-size"),
            ("struct Box(comptime type T) { *in T value; } struct Root { Box(Root) value; }", 0, None),
            ("struct Box(comptime type T) { Box(Box(T)) value; } struct Root { Box(i32) value; }", 1, "type.layout-limit"),
        ):
            with self.subTest(declarations=declarations):
                result = self.run_source("module app; " + declarations,
                                         "--check-types", "--diagnostic-format", "stable")
                self.assertEqual(status, result.returncode, result.stderr)
                if code:
                    self.assertIn(code, result.stderr)
                else:
                    self.assertNotIn("diagnostic\t", result.stderr)

    def test_struct_literal_fields_are_complete_and_contextually_checked(self):
        for initializer, status, code in (
            ("Point { x = 42, flag = true }", 0, None),
            ("Point { x = 256, flag = true }", 1, "type.literal-out-of-range"),
            ("Point { x = 1, flag = 2 }", 1, "type.incompatible-field"),
            ("Point { x = 1 }", 1, "type.missing-field"),
            ("Point { x = 1, x = 2, flag = true }", 1, "type.duplicate-field"),
        ):
            with self.subTest(initializer=initializer):
                result = self.run_source(
                    "module app; struct Point { u8 x; bool flag; } "
                    f"void check() {{ Point value = {initializer}; }}",
                    "--check-types", "--diagnostic-format", "stable",
                )
                self.assertEqual(status, result.returncode, result.stderr)
                if code:
                    self.assertIn(code, result.stderr)

    def test_generic_struct_literals_check_substituted_field_types(self):
        result = self.run_source(
            "module app; struct Box(comptime type T) { T value; } "
            "void check() { Box(bool) value = Box(bool) { value = 42 }; }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(1, result.returncode, result.stderr)
        self.assertIn("type.incompatible-field", result.stderr)

    def test_nullable_pointer_refinement_is_binding_and_branch_local(self):
        for body, status in (
            ("if (pointer != null) { return *pointer; } return 0;", 0),
            ("if (null != pointer) { return *(pointer); } return 0;", 0),
            ("if (pointer == null) { return 0; } else { return *pointer; }", 0),
            ("if (pointer != null && *pointer > 0) { return *pointer; } return 0;", 0),
            ("if (pointer == null || *pointer > 0) { return 0; } return 1;", 0),
            ("return *pointer;", 1),
            ("if (pointer != null) { pointer = null; return *pointer; } return 0;", 1),
            ("if (pointer != null) {} return *pointer;", 1),
        ):
            with self.subTest(body=body):
                result = self.run_source(
                    "module app; unsafe i32 read(?*in i32 pointer) { " + body + " }",
                    "--check-types", "--diagnostic-format", "stable",
                )
                self.assertEqual(status, result.returncode, result.stderr)
                if status:
                    self.assertIn("type.nullable-pointer", result.stderr)

    def test_field_refinement_distinguishes_owners_and_mutating_calls(self):
        prefix = ("module app; struct Holder { ?*in i32 pointer; "
                  "void reset(&inout self) { self.pointer = null; } } "
                  "void mutate(&inout Holder value) { value.pointer = null; } ")
        for body, status in (
            ("if (first.pointer != null) { return *first.pointer; } return 0;", 0),
            ("if (first.pointer != null) { return *second.pointer; } return 0;", 1),
            ("if (first.pointer != null) { mutate(first); return *first.pointer; } return 0;", 1),
            ("if (first.pointer != null) { first.reset(); return *first.pointer; } return 0;", 1),
            ("if (first.pointer != null) { first.pointer = null; return *first.pointer; } return 0;", 1),
        ):
            with self.subTest(body=body):
                result = self.run_source(
                    prefix + "unsafe i32 read(&inout Holder first, &in Holder second) { " + body + " }",
                    "--check-types", "--diagnostic-format", "stable",
                )
                self.assertEqual(status, result.returncode, result.stderr)
                if status:
                    self.assertIn("type.nullable-pointer", result.stderr)

    def test_nullable_pointer_return_requires_a_real_refinement(self):
        for body, status in (("return pointer;", 1),
                             ("if (pointer != null) { return pointer; } return fallback;", 0)):
            with self.subTest(body=body):
                result = self.run_source(
                    "module app; *in i32 choose(?*in i32 pointer, *in i32 fallback) { " + body + " }",
                    "--check-types", "--diagnostic-format", "stable",
                )
                self.assertEqual(status, result.returncode, result.stderr)
                if status:
                    self.assertIn("type.incompatible-return", result.stderr)

    def test_calls_invalidate_nullable_global_facts(self):
        result = self.run_source(
            "module app; ?*in i32 pointer = null; "
            "void reset() { pointer = null; } "
            "unsafe i32 read() { if (pointer != null) { reset(); return *pointer; } return 0; }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(1, result.returncode, result.stderr)
        self.assertIn("type.nullable-pointer", result.stderr)

    def test_writable_slice_arguments_preserve_container_access(self):
        for mode, expected in (("&inout", 0), ("&out", 0), ("&in", 1)):
            with self.subTest(mode=mode):
                result = self.run_source(
                    "module app; void fill(&out u8[] destination) {} "
                    f"void use_slice({mode} u8[] values) {{ fill(values[..]); }}",
                    "--check-types", "--diagnostic-format", "stable",
                )
                self.assertEqual(expected, result.returncode, result.stderr)
        result = self.run_source(
            "module app; void fill(&out u8[] destination) {} "
            "void use_array() { u8[4] values; fill(values[..]); }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(0, result.returncode, result.stderr)

    def test_borrow_capabilities_can_weaken_but_not_upgrade(self):
        for actual, expected, status in (("inout", "in", 0), ("inout", "out", 0),
                                         ("in", "inout", 1), ("out", "in", 1)):
            with self.subTest(actual=actual, expected=expected):
                result = self.run_source(
                    f"module app; void accept(&{expected} i32 value) {{}} "
                    f"void caller(&{actual} i32 value) {{ accept(value); }}",
                    "--check-types", "--diagnostic-format", "stable",
                )
                self.assertEqual(status, result.returncode, result.stderr)

    def test_bootstrap_graph_has_no_type_diagnostics(self):
        result = subprocess.run(
            [str(self.executable), "--check-types", "--diagnostic-format", "stable",
             "--module-root", str(ROOT / "selfhost"), "--module-root", str(ROOT / "jack"),
             str(ROOT / "selfhost/bootstrap/main.jack")],
            capture_output=True, text=True, timeout=180,
        )
        self.assertEqual(3, result.returncode, result.stderr)
        self.assertNotIn("diagnostic\t", result.stderr)
        self.assertIn("deferred\t", result.stderr)

    def test_builtin_length_contract_and_result_types(self):
        result = self.run_source(
            "module app; i32 count(&in u8[] values) { return len(values); } "
            "usize text_length(str text) { return len(text); }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(0, result.returncode, result.stderr)
        for expression, code in (("len(1)", "type.invalid-intrinsic"),
                                 ("len()", "type.call-arity"),
                                 ("len(1, 2)", "type.call-arity")):
            with self.subTest(expression=expression):
                result = self.run_source(
                    f"module app; i32 bad() {{ return {expression}; }}",
                    "--check-types", "--diagnostic-format", "stable",
                )
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn(code, result.stderr)

    def test_layout_intrinsics_have_types_without_evaluating_layouts(self):
        result = self.run_source(
            "module app; usize size() { return sizeof(i32) + alignof(i32); }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(0, result.returncode, result.stderr)
        result = self.run_source(
            "module app; usize size(comptime type T) { return sizeof(T); }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(3, result.returncode, result.stderr)
        self.assertIn("generic_body", result.stderr)

    def test_layout_queries_reject_values_callables_and_incomplete_types(self):
        prefix = ("module app; struct Box(comptime type T) { T value; } "
                  "extern \"c\" type Handle; interface Reader {} "
                  "i32 target() { return 1; } ")
        for expression, code in (("sizeof(1)", "parse.invalid-type"),
                                 ("alignof(target)", "type.not-a-type"),
                                 ("sizeof(Box)", "type.generic-arity"),
                                 ("sizeof(MaybeUninit)", "type.generic-arity"),
                                 ("sizeof(void)", "type.invalid-intrinsic"),
                                 ("alignof(type)", "type.invalid-intrinsic"),
                                 ("sizeof(Handle)", "type.invalid-intrinsic"),
                                 ("alignof(Reader)", "type.invalid-intrinsic")):
            with self.subTest(expression=expression):
                result = self.run_source(prefix + "usize check() { return " + expression + "; }",
                                         "--check-types", "--diagnostic-format", "stable")
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn(code, result.stderr)
        result = self.run_source("module app; struct Record { i32 value; } "
                                 "usize check() { return sizeof(&in Record) + alignof(*in Record); }",
                                 "--check-types", "--diagnostic-format", "stable")
        self.assertEqual(0, result.returncode, result.stderr)

    def test_layout_query_type_syntax_matches_stage0(self):
        from jack.parser import parse
        from tests.bootstrap_syntax_normalization import bootstrap_nodes, python_node

        source = ("module app; struct Record { i32 value; } "
                  "usize check() { return sizeof(&in Record) + alignof(*in Record) "
                  "+ sizeof(i32[4]) + alignof(?*inout Record); }")
        result = self.run_source(source, "--dump", "syntax")
        self.assertEqual(0, result.returncode, result.stderr)
        self.assertEqual(python_node(parse(source)), bootstrap_nodes(source, result.stdout))

    def test_array_literal_syntax_matches_stage_zero(self):
        from jack.parser import parse
        from tests.bootstrap_syntax_normalization import bootstrap_nodes, python_node

        source = ("u8[3] listed = [1, f(2), 3,]; u8[2] repeated = [1 + 2; N]; "
                  "u8[0] empty = []; i32 read = ([1, 2])[0];")
        entry = self.directory / "array-syntax.jack"
        entry.write_text(source)
        result = subprocess.run([str(self.executable), "--dump", "syntax", str(entry)],
                                capture_output=True, text=True, timeout=30)
        self.assertEqual(0, result.returncode, result.stderr)
        self.assertEqual(python_node(parse(source)), bootstrap_nodes(source, result.stdout))

    def test_required_type_result_classification_and_coverage(self):
        from tests.bootstrap_type_coverage import (
            assert_complete_type_classification, assert_type_coverage,
        )

        assert_complete_type_classification(ROOT / "selfhost/bootstrap/syntax.jack")
        source = ("module app; struct Point { i32 x; i32 read(&in self) { return self.x; } } "
                  "union Choice { none; some(i32 value); } "
                  "i32 check(&in Point point, &in Choice choice) { "
                  "i32 result = point.read(); { result = result + 1; } "
                  "if (result > 0) { return match (choice) { "
                  ".none => 0, .some(value) => value, }; } return result; } "
                  "i32[2] listed() { return [1, 2]; } u8[2] repeated = [1; 2];")
        entry = self.directory / "coverage.jack"
        entry.write_text(source)
        results = []
        for mode in ("syntax", "types"):
            result = subprocess.run([str(self.executable), "--dump", mode, str(entry)],
                                    capture_output=True, text=True, timeout=30)
            self.assertEqual(0, result.returncode, result.stderr)
            results.append(result.stdout)
        assert_type_coverage(entry, *results)
        # Removing all intrinsic records must be detected independently.
        damaged = "\n".join(row for row in results[1].splitlines()
                            if not row.startswith("typed\t"))
        with self.assertRaisesRegex(AssertionError, "intrinsic result"):
            assert_type_coverage(entry, results[0], damaged)

    def test_length_rejects_types_and_callables_without_generic_deferral(self):
        for expression, code in (("len(i32)", "type.invalid-intrinsic"),
                                 ("len(i32[4])", "type.invalid-index"),
                                 ("len(target)", "type.invalid-intrinsic")):
            with self.subTest(expression=expression):
                result = self.run_source("module app; i32 target() { return 1; } "
                                         "i32 check() { return " + expression + "; }",
                                         "--check-types", "--diagnostic-format", "stable")
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn(code, result.stderr)
                self.assertNotIn("deferred\t", result.stderr)

    def test_raw_pointer_creation_and_nullable_initialization_are_concrete(self):
        result = self.run_source(
            "module app; *in i32 address(&in i32 value) { return raw(&in value); } "
            "void check() { ?*in i32 pointer = null; bool empty = pointer == null; }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(0, result.returncode, result.stderr)
        for declaration in ("*in i32 pointer = null;", "bool flag = null;", "bool flag = 1 == null;"):
            with self.subTest(declaration=declaration):
                result = self.run_source(
                    "module app; void check() { " + declaration + " }",
                    "--check-types", "--diagnostic-format", "stable",
                )
                self.assertEqual(1, result.returncode, result.stderr)

    def test_builtin_conversions_validate_arity_categories_and_ranges(self):
        for expression, code in (("i32()", "type.call-arity"),
                                 ("i32(1, 2)", "type.call-arity"),
                                 ("i32(true)", "type.invalid-conversion"),
                                 ("u8(256)", "type.literal-out-of-range")):
            with self.subTest(expression=expression):
                result = self.run_source(
                    f"module app; void check() {{ i32 value = {expression}; }}",
                    "--check-types", "--diagnostic-format", "stable",
                )
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn(code, result.stderr)

    def test_unsafe_calls_and_pointer_reads_require_unsafe_context(self):
        for body, status in (("return read(pointer);", 1),
                             ("unsafe { return read(pointer); }", 0),
                             ("return *pointer;", 1),
                             ("unsafe { return *pointer; }", 0)):
            with self.subTest(body=body):
                result = self.run_source(
                    "module app; unsafe i32 read(*in i32 pointer) { return *pointer; } "
                    "i32 caller(*in i32 pointer) { " + body + " }",
                    "--check-types", "--diagnostic-format", "stable",
                )
                self.assertEqual(status, result.returncode, result.stderr)
                if status:
                    self.assertIn("type.unsafe-operation", result.stderr)

    def test_extern_c_and_comptime_parameters_reject_move_contracts(self):
        for source, code in (("extern \"c\" void consume(move i32 value);", "type.extern-c-move"),
                             ("void consume(comptime move i32 value) {}", "type.invalid-parameter-contract")):
            with self.subTest(source=source):
                result = self.run_source(
                    "module app; " + source,
                    "--check-types", "--diagnostic-format", "stable",
                )
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn(code, result.stderr)

    def test_explicit_errors_are_caught_or_propagated(self):
        prefix = "module app; struct Fault {} void fail() raises Fault { raise Fault {}; } "
        for body, clause, status in (("fail();", "", 1), ("fail();", "raises Fault", 0),
                                     ("try { fail(); } catch Fault {}", "", 0),
                                     ("try { fail(); } catch Fault { rethrow; }", "", 1),
                                     ("try { fail(); } catch Fault { rethrow; }", "raises Fault", 0)):
            with self.subTest(body=body, clause=clause):
                result = self.run_source(
                    prefix + f"void caller() {clause} {{ {body} }}",
                    "--check-types", "--diagnostic-format", "stable",
                )
                self.assertEqual(status, result.returncode, result.stderr)
                if status:
                    self.assertIn("type.unhandled-error", result.stderr)

    def test_generic_bodies_still_check_independent_explicit_error_contracts(self):
        result = self.run_source(
            "module app; struct Fault {} void fail() raises Fault { raise Fault {}; } "
            "void check(comptime bool flag) { fail(); }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(1, result.returncode, result.stderr)
        self.assertIn("type.unhandled-error", result.stderr)

    def test_nested_catches_do_not_catch_their_own_bodies(self):
        result = self.run_source('''module app;
            struct Fault {}
            void fail() raises Fault { raise Fault {}; }
            void caller() { try { fail(); } catch Fault { fail(); } }
        ''', "--check-types", "--diagnostic-format", "stable")
        self.assertEqual(1, result.returncode, result.stderr)
        self.assertEqual(1, result.stderr.count("type.unhandled-error"))
        result = self.run_source('''module app;
            struct Fault {}
            void fail() raises Fault { raise Fault {}; }
            void caller() { try { try { fail(); } catch Fault { rethrow; } } catch Fault {} }
        ''', "--check-types", "--diagnostic-format", "stable")
        self.assertEqual(0, result.returncode, result.stderr)

    def test_rethrow_requires_a_catch_and_handlers_affect_return_flow(self):
        result = self.run_source("module app; void bad() { rethrow; }",
                                 "--check-types", "--diagnostic-format", "stable")
        self.assertEqual(1, result.returncode, result.stderr)
        self.assertIn("type.rethrow-outside-catch", result.stderr)
        for handler, status in (("return 2;", 0), ("", 1)):
            with self.subTest(handler=handler):
                result = self.run_source(
                    "module app; struct Fault {} void fail() raises Fault { raise Fault {}; } i32 caller() { "
                    "try { fail(); return 1; } catch Fault { " + handler + " } }",
                    "--check-types", "--diagnostic-format", "stable",
                )
                self.assertEqual(status, result.returncode, result.stderr)
                if status:
                    self.assertIn("type.missing-return-path", result.stderr)

    def test_pointer_and_uninitialized_storage_intrinsics_are_typed(self):
        result = self.run_source('''module app;
            void use_pointer(*inout b8 pointer, usize count) {
                unsafe {
                    *inout i32 typed = pointer.cast(i32);
                    *inout i32 next = typed.offset(count);
                }
            }
            i32 use_slot(&inout MaybeUninit(i32) slot) {
                unsafe { slot.write(42); return slot.take(); }
            }
        ''', "--check-types", "--diagnostic-format", "stable")
        self.assertEqual(0, result.returncode, result.stderr)

    def test_memory_intrinsics_validate_arguments_and_access(self):
        for body, code in (("slot.write(true);", "type.incompatible-argument"),
                           ("slot.write();", "type.call-arity"),
                           ("slot.unknown();", "type.invalid-intrinsic")):
            with self.subTest(body=body):
                result = self.run_source(
                    "module app; void check(&inout MaybeUninit(i32) slot) { unsafe { " + body + " } }",
                    "--check-types", "--diagnostic-format", "stable",
                )
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn(code, result.stderr)

    def test_generic_function_calls_substitute_type_arguments_without_specializing_bodies(self):
        prefix = "module app; T identity(comptime type T: Copyable, T value) { return value; } "
        result = self.run_source(prefix + "i32 caller() { return identity(i32, 42); }",
                                 "--dump", "types", "--diagnostic-format", "stable")
        self.assertIn(result.returncode, (0, 3), result.stderr)
        self.assertNotIn("diagnostic\t", result.stderr)
        for body, code in (("i32 value = identity(i32, true);", "type.incompatible-argument"),
                           ("bool value = identity(i32, 42);", "type.incompatible-initializer")):
            with self.subTest(body=body):
                result = self.run_source(prefix + "void caller() { " + body + " }",
                                         "--check-types", "--diagnostic-format", "stable")
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn(code, result.stderr)

    def test_literal_comptime_arguments_substitute_array_extents(self):
        prefix = ("module app; &in i32[N] borrow_array(comptime usize N, &in i32[N] values) { return values; } ")
        for extent, status in ((4, 3), (3, 1)):
            with self.subTest(extent=extent):
                result = self.run_source(
                    prefix + f"void caller(&in i32[{extent}] values) {{ &in i32[4] result = borrow_array(4, values); }}",
                    "--check-types", "--diagnostic-format", "stable",
                )
                self.assertEqual(status, result.returncode, result.stderr)
                if status == 1:
                    self.assertIn("type.incompatible-argument", result.stderr)
        for signature, body, code in (
            ("&in MaybeUninit(i32) slot", "unsafe { slot.write(1); }", "type.mutable-borrow-required"),
            ("&inout MaybeUninit(i32) slot", "slot.write(1);", "type.unsafe-operation"),
            ("*in i32 pointer", "pointer.offset(1);", "type.unsafe-operation"),
            ("*in i32 pointer", "unsafe { pointer.cast(1); }", "parse.invalid-type"),
        ):
            with self.subTest(signature=signature, body=body):
                result = self.run_source(f"module app; void check({signature}) {{ {body} }}",
                                         "--check-types", "--diagnostic-format", "stable")
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn(code, result.stderr)

    def test_symbolic_array_identity_uses_bindings_and_ignores_parentheses(self):
        result = self.run_source("module app; void check(comptime i32 N, "
            "&in i32[N] first, &in i32[(N)] second, &in i32[N + 1] third, "
            "&in i32[(N + 1)] fourth, &in i32[1 + N] fifth) {} "
            "void other(comptime i32 N, &in i32[N] different) {}",
            "--dump", "types", "--diagnostic-format", "stable")
        self.assertEqual(3, result.returncode, result.stderr)
        parameters = [row.split("\t") for row in result.stdout.splitlines()
                      if row.startswith("parameter\t")]
        first = [row[4] for row in parameters if row[1] == "0"]
        second = [row[4] for row in parameters if row[1] == "1"]
        self.assertEqual(first[1], first[2])
        self.assertEqual(first[3], first[4])
        self.assertNotEqual(first[3], first[5])
        self.assertNotEqual(first[1], second[1])
        concrete = self.run_source("module app; i32[(4)] values = [0; 4];", "--check-types")
        self.assertEqual(0, concrete.returncode, concrete.stderr)

    def test_call_substitution_is_shared_by_effective_signature(self):
        source = ("module app; &in i32[N] select(comptime usize N, "
                  "&in i32[N] a, &in i32[N] b) { return a; } "
                  "void check(&in i32[4] values) { &in i32[4] result = select(4, values, values); }")
        result = self.run_source(source, "--dump", "types", "--diagnostic-format", "stable")
        self.assertEqual(3, result.returncode, result.stderr)
        self.assertNotIn("diagnostic\t", result.stderr)
        rows = [line.split("\t") for line in result.stdout.splitlines()]
        call = next(row for row in rows if row[0] == "call")
        environments = [row for row in rows if row[:2] == ["call-substitution", call[1]]]
        self.assertEqual(1, len(environments))
        bindings = [row for row in rows if row[:2] == ["substitution-binding", environments[0][2]]]
        self.assertEqual(1, len(bindings))
        self.assertEqual([str(source.index("N,")), str(source.index("N,") + 1)], bindings[0][4:6])
        parameters = [row for row in rows if row[:2] == ["call-parameter", call[1]]]
        self.assertEqual(call[7], parameters[1][4])
        self.assertEqual(call[7], parameters[2][4])

    def test_symbolic_signatures_match_independent_parsed_source(self):
        source = ("module app; struct Buffer(comptime type T, comptime i32 N) { T[N] values; } "
                  "void check(comptime i32 N, &in Buffer(u8, (N + 1)) buffer, "
                  "&in u8[(N + 1)] values) {}")
        entry = self.directory / "symbolic-signatures.jack"
        entry.write_text(source)
        result = subprocess.run(
            [str(self.executable), "--dump", "types", "--diagnostic-format", "stable", str(entry)],
            capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(3, result.returncode, result.stderr)
        self.assertNotIn("diagnostic\t", result.stderr)
        self.assertEqual(stage0_signatures(entry), bootstrap_signatures(result.stdout))

    def test_symbolic_conversions_are_structural_and_not_evaluated(self):
        result = self.run_source(
            "module app; void check(comptime i32 N, &in u8[usize(N)] a, "
            "&in u8[usize((N))] b, &in u8[usize(3)] c, &in u8[3] d) {}",
            "--dump", "types", "--diagnostic-format", "stable")
        self.assertEqual(3, result.returncode, result.stderr)
        self.assertNotIn("diagnostic\t", result.stderr)
        parameters = [row.split("\t")[4] for row in result.stdout.splitlines()
                      if row.startswith("parameter\t")]
        self.assertEqual(parameters[1], parameters[2])
        self.assertNotEqual(parameters[3], parameters[4])
        conversions = [row for row in result.stdout.splitlines()
                       if row.startswith("term\t") and "\tconversion\t" in row]
        self.assertEqual(2, len(conversions))

    def test_symbolic_aggregate_fields_preserve_names_and_order(self):
        result = self.run_source(
            "module app; struct Pair { i32 x; i32 y; } "
            "struct Holder(comptime Pair P) { i32 value; } "
            "void check(&in Holder(Pair { x = 1, y = 2 }) a, "
            "&in Holder(Pair { x = (1), y = 2 }) b, "
            "&in Holder(Pair { y = 1, x = 2 }) c) {}",
            "--dump", "types", "--diagnostic-format", "stable")
        self.assertEqual(0, result.returncode, result.stderr)
        self.assertNotIn("diagnostic\t", result.stderr)
        parameters = [row.split("\t")[4] for row in result.stdout.splitlines()
                      if row.startswith("parameter\t")]
        self.assertEqual(parameters[0], parameters[1])
        self.assertNotEqual(parameters[0], parameters[2])
        self.assertIn("\taggregate\tstruct_literal\t", result.stdout)
        self.assertIn("\taggregate\tstruct_literal_field\t", result.stdout)

    def test_symbolic_conversions_and_aggregates_match_source_projection(self):
        source = ("module app; struct Pair { i32 x; i32 y; } "
                  "struct Holder(comptime Pair P) { i32 value; } "
                  "void check(comptime i32 N, &in u8[usize(N)] values, "
                  "&in Holder(Pair { x = 1, y = (2) }) pair) {}")
        entry = self.directory / "symbolic-aggregates.jack"
        entry.write_text(source)
        result = subprocess.run(
            [str(self.executable), "--dump", "types", "--diagnostic-format", "stable", str(entry)],
            capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(3, result.returncode, result.stderr)
        self.assertNotIn("diagnostic\t", result.stderr)
        self.assertEqual(stage0_signatures(entry), bootstrap_signatures(result.stdout))

    def test_array_extents_have_intrinsic_integer_types(self):
        for extent in ("true", "1.5", "-1"):
            with self.subTest(extent=extent):
                result = self.run_source(f"module app; i32[{extent}] values;", "--check-types", "--diagnostic-format", "stable")
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn("type.invalid-extent", result.stderr)
        source = "module app; void check(comptime i32 N, &in i32[N + 1] values) {}"
        result = self.run_source(source, "--dump", "types", "--diagnostic-format", "stable")
        self.assertEqual(3, result.returncode, result.stderr)
        start = source.index("N + 1")
        expression = next(row.split("\t") for row in result.stdout.splitlines()
                          if row.startswith("typed\t") and row.split("\t")[3:5] == [str(start), str(start + 5)])
        self.assertEqual("known", expression[5])

    def test_concrete_body_is_complete(self):
        result = self.run_source(
            "module app; i32 answer() { return 1; }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(0, result.returncode)
        self.assertEqual("", result.stdout)
        self.assertEqual("", result.stderr)

    def test_invalid_declared_type_takes_precedence(self):
        result = self.run_source(
            "module app; Missing value;",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(1, result.returncode)
        self.assertIn("resolve.unknown-name", result.stderr)

    def test_concrete_stored_layout_cycles_are_rejected(self):
        result = self.run_source(
            "module app; struct Node { Node child; }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(1, result.returncode)
        self.assertIn("type.infinite-size", result.stderr)

    def test_pointer_indirection_breaks_stored_layout_recursion(self):
        result = self.run_source(
            "module app; struct Node { *in Node next; }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(0, result.returncode, result.stderr)

    def test_recursive_union_payload_layout_is_rejected(self):
        result = self.run_source(
            "module app; union Recursive { next(move Recursive value); }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(1, result.returncode)
        self.assertIn("type.infinite-size", result.stderr)

    def test_concrete_initializer_mismatch_is_reported(self):
        result = self.run_source(
            "module app; bool enabled = 42;",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(1, result.returncode)
        self.assertIn("type.incompatible-initializer", result.stderr)

    def test_field_and_constant_initializers_are_checked(self):
        result = self.run_source(
            "module app; struct Flags { bool enabled = 1; } "
            "const bool global_enabled = 1;",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(1, result.returncode)
        self.assertEqual(2, result.stderr.count("type.incompatible-initializer"))

    def test_integer_literal_narrowing_remains_deferred_to_range_rules(self):
        result = self.run_source(
            "module app; u8 small = 42;",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(0, result.returncode, result.stderr)
        self.assertNotIn("type.incompatible-initializer", result.stderr)

    def test_integer_literal_range_boundaries(self):
        accepted = self.run_source(
            "module app; u8 top = 255; i8 low = -128;",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(0, accepted.returncode, accepted.stderr)
        rejected = self.run_source(
            "module app; u8 too_big = 256; i8 too_low = -129; "
            "u8 negative = -1;",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(1, rejected.returncode)
        self.assertEqual(3, rejected.stderr.count("type.literal-out-of-range"))

    def test_literal_range_checks_include_intrinsic_types_and_parentheses(self):
        for declaration in ("i32 value = 2147483648;", "i32 value = -2147483649;",
                            "u8 value = (256);", "i64 value = 9223372036854775808;"):
            with self.subTest(declaration=declaration):
                result = self.run_source("module app; " + declaration, "--check-types", "--diagnostic-format", "stable")
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn("type.literal-out-of-range", result.stderr)

    def test_invalid_concrete_operators_are_not_pending_work(self):
        for body, code in (("i32 value = 1 + true;", "type.invalid-operator"),
                           ("unsafe { i32 value = *1; }", "type.invalid-dereference"),
                           ("i32 scalar = 1; &in i32 reference = &in scalar; i32 value = reference[0];", "type.invalid-index")):
            with self.subTest(body=body):
                result = self.run_source("module app; void check() { " + body + " }",
                                         "--dump", "types", "--diagnostic-format", "stable")
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn(code, result.stderr)
                self.assertNotIn("pending\t", result.stdout)

    def test_integer_literal_ranges_apply_to_calls_assignments_and_returns(self):
        result = self.run_source(
            "module app; void accept(u8 value) {} "
            "u8 bad_return() { return 256; } "
            "void bad_assignment() { u8 value = 0; value = 256; } "
            "void bad_call() { accept(256); }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(1, result.returncode)
        self.assertEqual(3, result.stderr.count("type.literal-out-of-range"))

    def test_concrete_call_arguments_and_arity_are_checked(self):
        result = self.run_source(
            "module app; void accept(i32 value) {} "
            "void wrong_type() { accept(true); } "
            "void wrong_arity() { accept(); }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(1, result.returncode)
        self.assertIn("type.incompatible-argument", result.stderr)
        self.assertIn("type.call-arity", result.stderr)

    def test_known_struct_field_access_is_typed(self):
        result = self.run_source(
            "module app; struct Point { i32 x; } "
            "i32 read(&in Point point) { return point.x; }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(0, result.returncode, result.stderr)

    def test_missing_member_on_known_struct_is_diagnosed(self):
        result = self.run_source(
            "module app; struct Point { i32 x; } "
            "i32 read(&in Point point) { return point.y; }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(1, result.returncode)
        self.assertIn("type.missing-member", result.stderr)

    def test_numeric_argument_conversion_is_accepted(self):
        result = self.run_source(
            "module app; void accept(i64 value) {} "
            "void caller() { accept(i32(7)); }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(0, result.returncode, result.stderr)
        self.assertNotIn("type.incompatible-argument", result.stderr)

    def test_concrete_methods_check_receiver_and_explicit_arguments(self):
        result = self.run_source(
            "module app; struct Point { i32 x; "
            "i32 read(&in self, i32 extra) { return self.x + extra; } } "
            "i32 caller(&in Point point) { return point.read(2); }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(0, result.returncode, result.stderr)

    def test_concrete_method_argument_errors(self):
        result = self.run_source(
            "module app; struct Point { "
            "void accept(&in self, i32 extra) {} } "
            "void caller(&in Point point) { point.accept(true); point.accept(); }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(1, result.returncode, result.stderr)
        self.assertIn("type.incompatible-argument", result.stderr)
        self.assertIn("type.call-arity", result.stderr)

    def test_immutable_fields_and_constants_reject_assignment(self):
        result = self.run_source(
            "module app; struct Point { i32 x; } const i32 fixed = 1; "
            "void caller(&in Point point) { point.x = 2; fixed = 3; }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(1, result.returncode, result.stderr)
        self.assertEqual(2, result.stderr.count("type.invalid-assignment-target"))

    def test_mutable_methods_and_implicit_borrows_require_writable_places(self):
        result = self.run_source(
            "module app; struct Point { i32 x; "
            "void change(&inout self) { self.x = 2; } } "
            "void update(&inout i32 value) {} "
            "void caller(&in Point point) { point.change(); update(point.x); }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(1, result.returncode, result.stderr)
        self.assertEqual(2, result.stderr.count("type.mutable-borrow-required"))

    def test_mutable_method_and_borrow_calls_are_complete(self):
        result = self.run_source(
            "module app; struct Point { i32 x; "
            "void change(&inout self) { self.x = 2; } } "
            "void update(&inout i32 value) {} "
            "void caller(&inout Point point) { point.change(); update(point.x); }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(0, result.returncode, result.stderr)

    def test_conditions_returns_assignments_and_operators_are_checked(self):
        result = self.run_source(
            "module app; "
            "i32 bad_return() { return true; } "
            "void bad_condition() { if (1) {} } "
            "void bad_assignment() { i32 value = 1; value = true; } "
            "bool bad_operator() { return 1 + true == 0; }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(1, result.returncode)
        self.assertIn("type.incompatible-return", result.stderr)
        self.assertIn("type.non-boolean-condition", result.stderr)
        self.assertIn("type.incompatible-assignment", result.stderr)
        self.assertIn("type.invalid-operator", result.stderr)

    def test_nonvoid_fallthrough_is_reported(self):
        result = self.run_source(
            "module app; i32 missing_return() { i32 value = 1; }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(1, result.returncode)
        self.assertIn("type.missing-return-path", result.stderr)

    def test_inferred_errors_do_not_hide_known_fallthrough(self):
        prefix = "module app; struct Fault {} void maybe() raises {} "
        for body in ("maybe();", "if (condition) { maybe(); }",
                     "try { maybe(); } catch Fault { return 1; }", "comptime print(1);"):
            with self.subTest(body=body):
                result = self.run_source(prefix + "i32 incomplete(bool condition) raises { " + body + " }",
                                         "--check-types", "--diagnostic-format", "stable")
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn("type.missing-return-path", result.stderr)

    def test_unknown_handler_reachability_has_a_precise_flow_dependency(self):
        result = self.run_source("module app; struct Fault {} void maybe() raises {} "
            "i32 depends() raises { try { maybe(); return 1; } catch Fault {} }",
            "--dump", "types", "--diagnostic-format", "stable")
        self.assertEqual(3, result.returncode, result.stderr)
        self.assertNotIn("diagnostic\t", result.stderr)
        pending = [row.split("\t") for row in result.stdout.splitlines() if row.startswith("pending\t")]
        flow = [row for row in pending if row[5] == "flow"]
        self.assertEqual(1, len(flow))
        self.assertEqual("inferred_errors", flow[0][4])

    def test_generic_wildcard_match_has_known_return_coverage(self):
        result = self.run_source("module app; i32 select(comptime type T, &in T value) { "
            "match (value) { _ { return 1; } } }",
            "--dump", "types", "--diagnostic-format", "stable")
        self.assertEqual(3, result.returncode, result.stderr)
        self.assertNotIn("diagnostic\t", result.stderr)
        pending = [row.split("\t") for row in result.stdout.splitlines() if row.startswith("pending\t")]
        self.assertFalse(any(row[5] == "flow" for row in pending))

    def test_type_dump_is_deterministic(self):
        source = "module app; i32 add(i32 a, i32 b) { return a + b; }"
        directory = self.directory / "deterministic-dump"
        directory.mkdir()
        entry = directory / "entry.jack"
        entry.write_text(source)
        first = subprocess.run(
            [str(self.executable), "--dump", "types", str(entry)],
            capture_output=True, text=True, timeout=30,
        )
        second = subprocess.run(
            [str(self.executable), "--dump", "types", str(entry)],
            capture_output=True, text=True, timeout=30,
        )
        self.assertEqual((first.returncode, first.stdout, first.stderr),
                         (second.returncode, second.stdout, second.stderr))
        self.assertEqual(0, first.returncode)
        self.assertIn("signature\t", first.stdout)
        self.assertIn("\ttype\t", first.stdout)
        self.assertIn("\tplace\t", first.stdout)
        self.assertNotIn("pending\t", first.stdout)

    def test_intrinsic_expression_checks_are_once_per_node(self):
        result = self.run_source(
            "module app; i32 sum(i32 a, i32 b) { return (a + b) * (a + b); }",
            "--dump", "types", "--diagnostic-format", "stable",
        )
        self.assertEqual(0, result.returncode, result.stderr)
        fields = result.stdout.splitlines()[0].split("\t")
        self.assertEqual(["checking", "expressions", "9", "requests"], fields[:4])
        self.assertGreaterEqual(int(fields[4]), 9)

    def test_contextual_conversions_preserve_intrinsic_literal_types(self):
        result = self.run_source(
            "module app; u8 narrow() { u8 value = 42; return 7; }",
            "--dump", "types", "--diagnostic-format", "stable",
        )
        self.assertEqual(0, result.returncode, result.stderr)
        conversions = [line.split("\t") for line in result.stdout.splitlines()
                       if line.startswith("conversion\t")]
        self.assertEqual({"initializer", "return"}, {item[-1] for item in conversions})
        self.assertTrue(all(item[-3] != item[-2] for item in conversions))

    def test_qualifier_comments_and_whitespace_do_not_change_access(self):
        result = self.run_source(
            "module app; struct Point { i32 x; } "
            "void change(& /* out */ inout Point point) { point.x = 2; } "
            "void read(& /* inout */ in Point point) { point.x = 3; }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(1, result.returncode, result.stderr)
        self.assertEqual(1, result.stderr.count("type.invalid-assignment-target"))

    def test_syntax_qualifiers_have_exact_tokens_and_typed_modes(self):
        from tests.bootstrap_syntax_normalization import read_dump

        source = ("module app; struct Point { void read(& /* trivia */ in self) {} } "
                  "void use(&out i32 a, *in i32 b, ?*inout i32 c) {}")
        result = self.run_source(source, "--dump", "syntax")
        self.assertEqual(0, result.returncode, result.stderr)
        nodes, _ = read_dump(result.stdout)
        qualifiers = [node for node in nodes.values() if "access" in node.values]
        self.assertEqual(4, len(qualifiers))
        for node in qualifiers:
            start, end = node.fields["mode"]
            self.assertEqual(node.values["access"], source[start:end])

    def test_concrete_member_targets_retain_original_declaration_spans(self):
        source = ("module app; struct Point { i32 x; "
                  "i32 read(&in self) { return self.x; } } "
                  "i32 caller(&in Point point) { return point.read(); }")
        result = self.run_source(source, "--dump", "types")
        self.assertEqual(0, result.returncode, result.stderr)
        targets = [line.split("\t") for line in result.stdout.splitlines()
                   if line.startswith("target\t") and not line.endswith("\tbuiltin")]
        declaration_names = {source[int(row[-2]):int(row[-1])] for row in targets}
        self.assertTrue({"read", "x"}.issubset(declaration_names), result.stdout)

    def test_typed_mode_is_exclusive(self):
        result = self.run_source(
            "module app;", "--check-types", "--dump", "types",
        )
        self.assertEqual(2, result.returncode)

    def test_comptime_body_is_not_executed(self):
        result = self.run_source(
            'module app; comptime print("SHOULD_NOT_RUN");',
            "--check-types",
        )
        self.assertEqual(3, result.returncode)
        self.assertNotIn("SHOULD_NOT_RUN", result.stdout + result.stderr)

    def test_pending_checks_have_one_deterministic_record(self):
        result = self.run_source(
            'module app; comptime print("NOT_EXECUTED");',
            "--dump", "types", "--diagnostic-format", "stable",
        )
        self.assertEqual(3, result.returncode)
        pending = [line for line in result.stdout.splitlines()
                   if line.startswith("pending\t")]
        self.assertEqual(1, len(pending), result.stdout)
        self.assertIn("\texpression\t", pending[0])
        self.assertNotIn("NOT_EXECUTED", result.stdout + result.stderr)

    def test_concrete_match_return_is_complete(self):
        result = self.run_source('''
            module app;
            union Choice { first; second; }
            i32 choose(&in Choice value) {
                return match (value) { .first => 1, .second => 2, };
            }
        ''', "--dump", "types", "--diagnostic-format", "stable")
        self.assertEqual(0, result.returncode, result.stderr)
        self.assertNotIn("dependent_match", result.stdout)
        self.assertNotIn("error", result.stderr)

    def test_generic_struct_literal_reuses_its_type_expression_result(self):
        result = self.run_source('''
            module app;
            struct Box(comptime type T: Copyable) { T item; }
            void build() { Box(i32) value = Box(i32) { item = 1 }; }
        ''', "--dump", "types", "--diagnostic-format", "stable")
        self.assertIn(result.returncode, (0, 3), result.stderr)
        self.assertNotIn("project.invalid-reference", result.stderr)

    def test_std_memory_generic_value_arguments(self):
        result = subprocess.run(
            [str(self.executable), "--check-types", "--module-root",
             str(ROOT / "jack"), str(ROOT / "jack/std/memory.jack")],
            capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(3, result.returncode, result.stderr)
        self.assertNotIn("error[", result.stderr)

    def test_slice_uses_element_type_not_container_type(self):
        result = self.run_source('''
            module app;
            void inspect(&in i32[] values) {}
            void slices(&in i32[] input) {
                i32[4] values;
                inspect(values[1..3]);
                inspect(input[..]);
            }
        ''', "--check-types", "--diagnostic-format", "stable")
        self.assertEqual(0, result.returncode, result.stderr)

    def test_non_container_slice_is_an_error_not_pending(self):
        result = self.run_source(
            "module app; void bad() { i32 value = 1; i32[] items = value[0..1]; }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(1, result.returncode, result.stderr)
        self.assertIn("type.invalid-slice", result.stderr)

    def test_generic_field_and_method_types_use_supplied_arguments(self):
        result = self.run_source('''
            module app;
            struct Box(comptime type T: Copyable) {
                T item;
                T read(&in self) { return self.item; }
                void write(&inout self, T value) { self.item = value; }
            }
            i32 read(&inout Box(i32) box) {
                i32 value = box.item;
                box.write(2);
                return box.read();
            }
        ''', "--dump", "types", "--diagnostic-format", "stable")
        self.assertIn(result.returncode, (0, 3), result.stderr)
        self.assertNotIn("diagnostic\t", result.stderr)
        self.assertIn("\tknown\t", result.stdout)

    def test_substituted_generic_members_reject_concrete_mismatches(self):
        result = self.run_source('''
            module app;
            struct Box(comptime type T: Copyable) {
                T item;
                T read(&in self) { return self.item; }
                void write(&inout self, T value) { self.item = value; }
            }
            i32 read(&inout Box(bool) box) {
                i32 value = box.item;
                box.write(2);
                return box.read();
            }
        ''', "--check-types", "--diagnostic-format", "stable")
        self.assertEqual(1, result.returncode, result.stderr)
        for code in ("type.incompatible-initializer", "type.incompatible-argument", "type.incompatible-return"):
            self.assertIn(code, result.stderr)

    def test_symbolic_checks_defer_without_hiding_concrete_errors(self):
        source = '''
            module app;
            void check(comptime type T, T input) {
                i32 dependent = input;
                bool comparison = input == input;
                bool invalid = 42;
            }
        '''
        result = self.run_source(source, "--dump", "types", "--diagnostic-format", "stable")
        self.assertEqual(1, result.returncode, result.stderr)
        self.assertEqual(1, result.stderr.count("type.incompatible-initializer"), result.stderr)
        self.assertNotIn("type.invalid-operator", result.stderr)
        self.assertIn("generic_body", result.stdout)

    def test_fieldless_union_equality_is_concrete(self):
        result = self.run_source('''
            module app;
            union Choice { first; second; }
            bool equals(Choice left, Choice right) { return left == right; }
        ''', "--check-types", "--diagnostic-format", "stable")
        self.assertEqual(0, result.returncode, result.stderr)

    def test_union_variant_values_and_construction_are_concrete(self):
        result = self.run_source('''
            module app;
            union Choice { empty; number(i32 value); }
            Choice empty() { return Choice.empty; }
            Choice number() { return Choice.number(42); }
        ''', "--check-types", "--diagnostic-format", "stable")
        self.assertEqual(0, result.returncode, result.stderr)

    def test_union_variant_construction_checks_payloads(self):
        for expression, code in (("Choice.number(true)", "type.incompatible-argument"),
                                 ("Choice.number()", "type.call-arity")):
            with self.subTest(expression=expression):
                result = self.run_source(
                    "module app; union Choice { empty; number(i32 value); } "
                    f"Choice make() {{ return {expression}; }}",
                    "--check-types", "--diagnostic-format", "stable",
                )
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn(code, result.stderr)

    def test_payload_union_equality_and_fieldless_ordering_are_rejected(self):
        for declaration, operation in (
            ("union Choice { first; second; }", "<"),
            ("union Choice { first(i32 value); second; }", "=="),
        ):
            with self.subTest(declaration=declaration, operation=operation):
                result = self.run_source(
                    f"module app; {declaration} bool compare(Choice left, Choice right) "
                    f"{{ return left {operation} right; }}",
                    "--check-types", "--diagnostic-format", "stable",
                )
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn("type.invalid-operator", result.stderr)

    def test_concrete_match_validation(self):
        for arms, code in (
            (".first => 1,", "type.non-exhaustive-match"),
            (".first => 1, .first => 2, .second => 3,", "type.duplicate-match-arm"),
            (".first => 1, .second => true,", "type.match-result"),
            ("_ => 0, .first => 1,", "type.unreachable-match-arm"),
            (".missing => 1, .second => 2,", "type.unknown-variant"),
        ):
            with self.subTest(code=code):
                result = self.run_source(
                    "module app; union Choice { first; second; } "
                    "i32 choose(&in Choice value) { return match (value) { " + arms + " }; }",
                    "--check-types", "--diagnostic-format", "stable",
                )
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn(code, result.stderr)

    def test_owned_place_match_requires_explicit_contract(self):
        result = self.run_source(
            "module app; union Choice { first; second; } "
            "i32 choose(Choice value) { return match (value) { .first => 1, .second => 2, }; }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(1, result.returncode, result.stderr)
        self.assertIn("type.match-ownership", result.stderr)

    def test_statement_match_return_paths_are_checked(self):
        for second, expected in (("return 2;", 0), ("", 1)):
            with self.subTest(second=second):
                result = self.run_source(
                    "module app; union Choice { first; second; } "
                    "i32 choose(&in Choice value) { match (value) { "
                    ".first { return 1; } .second { " + second + " } } }",
                    "--check-types", "--diagnostic-format", "stable",
                )
                self.assertEqual(expected, result.returncode, result.stderr)
                if expected:
                    self.assertIn("type.missing-return-path", result.stderr)

    def test_match_payload_bindings_are_typed_before_arm_bodies(self):
        for mode in ("&in", "&inout", "move"):
            with self.subTest(mode=mode):
                parameter = "Choice value" if mode == "move" else f"{mode} Choice value"
                scrutinee = "move value" if mode == "move" else "value"
                result = self.run_source(
                    "module app; union Choice { first(i32 item); second; } "
                    f"i32 choose({parameter}) {{ return match ({scrutinee}) {{ "
                    ".first(item) => item, .second => 0, }; }",
                    "--dump", "types", "--diagnostic-format", "stable",
                )
                self.assertEqual(0, result.returncode, result.stderr)
                self.assertNotIn("dependent_match", result.stdout)

    def test_shift_result_keeps_left_type_with_different_count_type(self):
        result = self.run_source(
            "module app; u64 shift(u64 value, u32 count) { return value << count; }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(0, result.returncode, result.stderr)

    def test_unsafe_block_preserves_return_flow(self):
        result = self.run_source(
            "module app; i32 read() { unsafe { return 1; } }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(0, result.returncode, result.stderr)

    def test_borrowed_integer_index_is_read_as_a_value(self):
        result = self.run_source(
            "module app; i32 read(&in i32[] values, &in usize index) { return values[index]; }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(0, result.returncode, result.stderr)

    def test_write_only_borrows_cannot_supply_index_condition_or_operator_values(self):
        for statement in ("i32 value = values[index];", "bool same = index == index;",
                          "usize inverted = ~index;"):
            with self.subTest(statement=statement):
                result = self.run_source(
                    "module app; void check(&in i32[] values, &out usize index) { " + statement + " }",
                    "--check-types", "--diagnostic-format", "stable",
                )
                self.assertEqual(1, result.returncode, result.stderr)
                self.assertIn("type.unreadable-value", result.stderr)
        result = self.run_source(
            "module app; void check(&out bool flag) { if (flag) {} }",
            "--check-types", "--diagnostic-format", "stable",
        )
        self.assertEqual(1, result.returncode, result.stderr)
        self.assertIn("type.unreadable-value", result.stderr)

    def test_concrete_expression_types_match_independent_stage0_projection(self):
        fixtures = (
            "module app; i32 add(i32 a, i32 b) { return a + b; } "
            "i32 caller() { i32 value = add(1, 2); return value * 3; }",
            'module app; str text() { return "caf\u00e9"; } '
            'bool compare() { return text() == "caf\u00e9"; }',
            "module app; struct Point { i32 x; } "
            "i32 read(&in Point point) { return point.x; }",
            "module app; u64 shift(u64 value, u32 count) { return value >> count; }",
        )
        for index, source in enumerate(fixtures):
            with self.subTest(index=index):
                entry = self.directory / f"projection-{index}.jack"
                entry.write_text(source)
                expected = stage0_expression_types(entry)
                result = subprocess.run(
                    [str(self.executable), "--dump", "types", "--diagnostic-format", "stable", str(entry)],
                    capture_output=True, text=True, timeout=30,
                )
                self.assertEqual(0, result.returncode, result.stderr)
                actual = bootstrap_expression_types(result.stdout)
                self.assertTrue(expected)
                for occurrence, type_identity in expected.items():
                    self.assertIn(occurrence, actual, (occurrence, result.stdout))
                    self.assertEqual(type_identity, actual[occurrence], occurrence)

    def test_concrete_targets_match_independent_stage0_decisions(self):
        fixtures = (
            "module app; i32 add(i32 a, i32 b) { return a + b; } "
            "i32 caller() { return add(1, 2); }",
            "module app; struct Point { i32 x; i32 read(&in self) { return self.x; } } "
            "struct Outer { Point point; &in Point get(&in self) { return &in self.point; } } "
            "i32 read(&in Outer outer) { return outer.get().read() + outer.point.x; }",
            "module app; union Choice { first(i32 value); second; } "
            "i32 choose(&in Choice value) { return match (value) { "
            ".first(item) => item, .second => 0, }; }",
        )
        for index, source in enumerate(fixtures):
            with self.subTest(index=index):
                entry = self.directory / f"targets-{index}.jack"
                entry.write_text(source)
                expected = stage0_declaration_targets(entry)
                result = subprocess.run(
                    [str(self.executable), "--dump", "types", "--diagnostic-format", "stable", str(entry)],
                    capture_output=True, text=True, timeout=30,
                )
                self.assertEqual(0, result.returncode, result.stderr)
                actual = bootstrap_declaration_targets(result.stdout)
                self.assertTrue(expected)
                for occurrence, declaration in expected.items():
                    self.assertIn(occurrence, actual, occurrence)
                    self.assertEqual(declaration, actual[occurrence], occurrence)

    def test_contextual_conversions_match_independent_stage0_checks(self):
        source = ("module app; void accept(u8 value) {} "
                  "u8 narrow() { u8 value = 42; value = 7; accept(3); return 4; } "
                  'u8 after_text() { str value = "caf\u00e9"; return 6; }')
        entry = self.directory / "conversions.jack"
        entry.write_text(source)
        expected = stage0_contextual_conversions(entry)
        result = subprocess.run(
            [str(self.executable), "--dump", "types", "--diagnostic-format", "stable", str(entry)],
            capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(0, result.returncode, result.stderr)
        self.assertEqual({"initializer", "assignment", "return", "call"},
                         {key[-1] for key in expected})
        actual = bootstrap_contextual_conversions(result.stdout)
        self.assertEqual(expected, actual)


if __name__ == "__main__":
    unittest.main()
