import io
import unittest
from contextlib import redirect_stdout

from jack.ast_nodes import EnumDeclaration, Match
from jack.cleanup_lowering_pass import lower_hir_static_cleanups
from jack.compile_time_pass import CompileTimeError, apply_compile_time_pass
from jack.hir_lowering_pass import lower_to_hir
from jack.interpreter import Interpreter
from jack.llvm_emit_pass import emit_hir_llvm
from jack.c_emit_pass import emit_hir_c
from jack.parser import parse, parse_recovering
from jack.semantic_pass import SemanticError, validate_runtime_ast


class SumTypeTests(unittest.TestCase):
    def test_fieldless_variant_is_a_temporary_for_move_parameters(self):
        program = self.hir('''
            union State { absent; present(i32 value); }
            i32 consume(move State state) {
                return match (move state) { .absent => 7, .present(value) => value, };
            }
            print(consume(State.absent));
            print(consume(State.absent));
        ''')
        output = io.StringIO()
        with redirect_stdout(output):
            Interpreter().eval_hir_program(program)
        self.assertEqual('consume(State.absent) = 7\n' * 2, output.getvalue())
        self.assertIn('switch', emit_hir_llvm(program))
        self.assertIn('switch', emit_hir_c(program))

    def test_methods_follow_reborrowed_union_payloads(self):
        program = self.hir('''
            struct Point {
                i32 value;
                void set(&inout self, i32 value) { self.value = value; }
                i32 get(&in self) { return self.value; }
            }
            union Item { some(Point point); }
            Item item = Item.some(Point { value = 1 });
            match (&inout item) {
                .some(point) {
                    &inout Point alias = &inout point;
                    alias.set(42);
                    print(alias.get());
                    alias.value = 43;
                    print(alias.value);
                }
            }
            print(match (&in item) { .some(point) => point.get(), });
        ''')
        output = io.StringIO()
        with redirect_stdout(output):
            Interpreter().eval_hir_program(program)
        self.assertEqual('alias.get() = 42\nalias.value = 43\n<expr> = 43\n', output.getvalue())

    def test_uninitialized_union_storage_is_not_default_constructed(self):
        program = self.hir('''
            union Payload { item(i32 value); }
            Payload make() {
                Payload result;
                result = Payload.item(42);
                return result;
            }
            print(match (make()) { .item(value) => value, });
        ''')
        output = io.StringIO()
        with redirect_stdout(output):
            Interpreter().eval_hir_program(program)
        self.assertEqual('<expr> = 42\n', output.getvalue())
        self.assertIn('switch', emit_hir_llvm(program))
        self.assertIn('switch', emit_hir_c(program))

    def test_nested_statement_matches_can_return_from_function(self):
        source = '''
            union Inner { absent; present(i32 value); }
            union Outer { item(Inner inner); }
            i32 extract(&in Outer outer) {
                match (outer) {
                    .item(inner) {
                        match (inner) {
                            .absent { return 0; }
                            .present(value) { return value; }
                        }
                    }
                }
                return 0 - 1;
            }
            Inner inner = Inner.present(42);
            Outer outer = Outer.item(inner);
            print(extract(outer));
        '''
        program = self.hir(source)
        output = io.StringIO()
        with redirect_stdout(output):
            Interpreter().eval_hir_program(program)
        self.assertIn('42', output.getvalue())
        self.assertIn('switch', emit_hir_llvm(program))
        self.assertIn('switch', emit_hir_c(program))

    def runtime_ast(self, source: str):
        return apply_compile_time_pass(parse(source))

    def hir(self, source: str):
        return lower_hir_static_cleanups(lower_to_hir(self.runtime_ast(source)))

    def test_parses_generic_union_and_both_match_forms(self):
        ast = parse('''
            union Option(comptime type T) { none; some(move T value); }
            void inspect(&in Option(i32) value) {
                match (value) { .none { } .some(item) { print(item); } }
                i32 result = match (value) { .none => 0, .some(_) => 1, };
            }
        ''')

        self.assertIsInstance(ast[0], EnumDeclaration)
        self.assertIsInstance(ast[1].body[0], Match)
        self.assertIsInstance(ast[1].body[1].expr, Match)

    def test_recovery_retains_variants_after_bad_member(self):
        result = parse_recovering('union E { first; broken(,); later; }')

        self.assertTrue(result.diagnostics)
        self.assertEqual(['first', 'broken', 'later'], [v.name for v in result.statements[0].variants])

    def test_generates_nominal_union_from_comptime_string_slice(self):
        ast = self.runtime_ast('''
            comptime str[2] names;
            comptime names[0] = "none";
            comptime names[1] = "some";
            pub comptime type Choice = Union(names[..]);
            Choice value = Choice.none;
        ''')

        self.assertIsInstance(ast[0], EnumDeclaration)
        self.assertTrue(ast[0].public)
        self.assertEqual(['none', 'some'], [variant.name for variant in ast[0].variants])
        validate_runtime_ast(ast)

    def test_generates_union_with_payload_metadata(self):
        ast = self.runtime_ast('''
            comptime UnionVariant[2] variants;
            comptime variants[0] = variant("none");
            comptime variants[1] = variant(
                "some", move_field("value", i32)
            );
            comptime type Choice = Union(variants[..]);
            Choice value = Choice.some(42);
        ''')

        payload = ast[0].variants[1].parameters[0]
        self.assertEqual(('value', 'i32', 'move'), (
            payload.name, payload.type.name, payload.passing_mode
        ))
        validate_runtime_ast(ast)

    def test_computed_type_alias_preserves_identity(self):
        ast = self.runtime_ast('''
            comptime str[1] names;
            comptime names[0] = "ready";
            comptime type State = Union(names[..]);
            comptime type Alias = State;
            Alias state = State.ready;
        ''')

        self.assertEqual('State', ast[1].type.name)

    def test_computed_type_binding_is_immutable(self):
        with self.assertRaisesRegex(CompileTimeError, 'immutable'):
            self.runtime_ast('''
                comptime str[1] names;
                comptime names[0] = "ready";
                comptime type State = Union(names[..]);
                comptime State = i32;
            ''')

    def test_requires_explicit_ownership_for_owned_place(self):
        ast = self.runtime_ast('union E { a; } void f() { E value = E.a; match (value) { .a { } } }')
        with self.assertRaisesRegex(SemanticError, 'requires &in, &inout, or move'):
            validate_runtime_ast(ast)

    def test_requires_exhaustive_nonduplicate_arms(self):
        ast = self.runtime_ast('union E { a; b; } void f(&in E value) { match (value) { .a { } } }')
        with self.assertRaisesRegex(SemanticError, 'Non-exhaustive match'):
            validate_runtime_ast(ast)

    def test_rejects_infinitely_sized_enum(self):
        ast = self.runtime_ast('union Recursive { next(move Recursive value); }')
        with self.assertRaisesRegex(SemanticError, 'Infinitely sized aggregate layout'):
            validate_runtime_ast(ast)

    def test_generic_consuming_match_executes(self):
        program = lower_to_hir(self.runtime_ast('''
            union Option(comptime type T) { none; some(move T value); }
            void run() {
                Option(i32) value = Option(i32).some(7);
                i32 result = match (move value) { .none => 0, .some(item) => item, };
                print(result);
            }
            run();
        '''))
        output = io.StringIO()
        with redirect_stdout(output):
            Interpreter().eval_hir_program(program)
        self.assertEqual('result = 7\n', output.getvalue())

    def test_c_emits_tagged_union_and_switch(self):
        source = emit_hir_c(self.hir('''
            union E { a; b(i32 value); }
            E item = E.b(3);
            match (&in item) { .a { } .b(value) { print(value); } }
        '''))
        self.assertIn('uint32_t jack_tag;', source)
        self.assertIn('union {', source)
        self.assertIn('switch (', source)

    def test_llvm_emits_tagged_storage_and_switch(self):
        source = emit_hir_llvm(self.hir('''
            union E { a; b(i32 value); }
            E item = E.b(3);
            i32 result = match (&in item) { .a => 0, .b(value) => value, };
        '''))
        self.assertIn('switch i32', source)
        self.assertIn('E$variant$b', source)


if __name__ == '__main__':
    unittest.main()
