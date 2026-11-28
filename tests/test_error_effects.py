import io
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path

from jack.ast_nodes import (
    FunctionDeclaration,
    Raise,
    Rethrow,
    StructLiteralExpression,
    Try,
    TypeDeclaration,
    VariableExpression,
)
from jack.cleanup_lowering_pass import (
    HIRStaticCleanupLoweringPass,
    lower_hir_static_cleanups,
)
from jack.compile_time_pass import apply_compile_time_pass
from jack.hir_lowering_pass import lower_to_hir
from jack.hir_nodes import (
    HIRPrint,
    HIRAssignment,
    HIRBlock,
    HIRCallExpression,
    HIRExpressionStatement,
    HIRFunctionDeclaration,
    HIRIf,
    HIRRaise,
    HIRRethrow,
    HIRTry,
    HIRErrorCleanup,
    HIRVariableDeclaration,
    HIRWhile,
)
from jack.interpreter import Interpreter
from jack.module_loader import load_source_file
from jack.parser import parse
from jack.semantic_pass import SemanticError, validate_runtime_ast


def compile_and_validate(source: str):
    return validate_runtime_ast(apply_compile_time_pass(parse(source), print_handler=None))


def access_error_source() -> str:
    return '''
        struct AccessError {
            i32 code;
        }
    '''


def fail_source(value: int = 7) -> str:
    return f'''
        void fail() raises AccessError {{
            AccessError err;
            err.code = {value};
            raise err;
        }}
    '''


def fail_literal_source(value: int = 7) -> str:
    return f'''
        void fail() raises AccessError {{
            raise AccessError {{ code = {value} }};
        }}
    '''


class ErrorEffectsTests(unittest.TestCase):
    def test_hir_cleanup_lowering_runs_deferred_statements_before_return(self):
        program = lower_to_hir(compile_and_validate('''
            void run() {
                defer print(1);
                return;
            }
        '''))

        lowered = lower_hir_static_cleanups(program)
        function = next(
            declaration
            for declaration in lowered.declarations
            if isinstance(declaration, HIRFunctionDeclaration)
        )

        self.assertEqual(
            ['HIRBlock', 'HIRReturn'],
            [type(statement).__name__ for statement in function.body],
        )
        self.assertIsInstance(function.body[0].body[0], HIRPrint)

    def test_hir_cleanup_lowering_wraps_raising_calls(self):
        program = lower_to_hir(compile_and_validate(
            access_error_source() + fail_source() + '''
                void caller() raises AccessError {
                    errdefer print(1);
                    fail();
                }
            '''
        ))

        lowered = lower_hir_static_cleanups(program)
        caller = next(
            declaration
            for declaration in lowered.declarations
            if isinstance(declaration, HIRFunctionDeclaration)
            and declaration.name == 'caller'
        )
        wrapped = caller.body[0]

        # One cleanup path serves every error; propagation is implicit.
        self.assertIsInstance(wrapped, HIRErrorCleanup)
        self.assertEqual('fail', wrapped.body[0].expr.target.name)
        self.assertIsInstance(wrapped.cleanup[0].body[0], HIRPrint)
        self.assertFalse(any(isinstance(statement, HIRRethrow) for statement in wrapped.cleanup))

    def test_hir_cleanup_lowering_copies_raise_payload(self):
        program = lower_to_hir(compile_and_validate(
            access_error_source() + '''
                void caller() raises AccessError {
                    defer print(1);
                    AccessError err;
                    err.code = 9;
                    raise err;
                }
            '''
        ))

        lowered = lower_hir_static_cleanups(program)
        caller = next(
            declaration
            for declaration in lowered.declarations
            if isinstance(declaration, HIRFunctionDeclaration)
            and declaration.name == 'caller'
        )

        # The payload is evaluated before deferred statements run.
        self.assertIsInstance(caller.body[2], HIRVariableDeclaration)
        self.assertEqual('jack_cleanup_error_value_1', caller.body[2].symbol.name)
        self.assertIsInstance(caller.body[3], HIRAssignment)
        self.assertIsInstance(caller.body[4].body[0], HIRPrint)
        self.assertIsInstance(caller.body[5], HIRRaise)

    def test_parser_reads_struct_error_raises_and_raise_statements(self):
        ast = parse(access_error_source() + '''
            void fail() raises AccessError {
                AccessError err;
                err.code = 7;
                raise err;
            }

            void caller() raises {
                fail();
            }
        ''')

        self.assertEqual(TypeDeclaration, type(ast[0]))
        self.assertEqual('AccessError', ast[0].name)
        self.assertEqual(['code'], [field.name for field in ast[0].fields])
        self.assertEqual(FunctionDeclaration, type(ast[1]))
        self.assertEqual(['AccessError'], [error.name for error in ast[1].raises])
        self.assertFalse(ast[1].raises_inferred)
        self.assertEqual(Raise, type(ast[1].body[2]))
        self.assertEqual(VariableExpression('err'), ast[1].body[2].expr)
        self.assertTrue(ast[2].raises_inferred)

    def test_parser_reads_struct_literal_raise_payload(self):
        ast = parse(access_error_source() + '''
            void fail() raises AccessError {
                raise AccessError { code = 7 };
            }
        ''')

        payload = ast[1].body[0].expr
        self.assertEqual(StructLiteralExpression, type(payload))
        self.assertEqual('AccessError', payload.type_ref.name)
        self.assertEqual(['code'], [field.name for field in payload.fields])

    def test_semantic_accepts_struct_literal_error_payload(self):
        ast = compile_and_validate(access_error_source() + fail_literal_source() + '''
            void caller() raises AccessError {
                fail();
            }
        ''')

        self.assertTrue(ast)

    def test_semantic_accepts_declared_error_propagation(self):
        ast = compile_and_validate(access_error_source() + fail_source() + '''
            void caller() raises AccessError {
                fail();
            }
        ''')

        self.assertTrue(ast)

    def test_semantic_rejects_undeclared_error_propagation(self):
        with self.assertRaisesRegex(SemanticError, 'does not declare it'):
            compile_and_validate(access_error_source() + fail_source() + '''
                void caller() {
                    fail();
                }
            ''')

    def test_semantic_rejects_top_level_raising_calls(self):
        with self.assertRaisesRegex(SemanticError, 'top-level code cannot propagate'):
            compile_and_validate(access_error_source() + fail_source() + '''
                fail();
            ''')

    def test_compile_time_pass_infers_bare_raises(self):
        compiled = apply_compile_time_pass(parse(access_error_source() + '''
            void fail() raises {
                AccessError err;
                err.code = 7;
                raise err;
            }

            void caller() raises {
                fail();
            }
        '''), print_handler=None)

        functions = {node.name: node for node in compiled if type(node) is FunctionDeclaration}
        self.assertEqual(['AccessError'], [error.name for error in functions['fail'].raises])
        self.assertEqual(['AccessError'], [error.name for error in functions['caller'].raises])
        self.assertFalse(functions['fail'].raises_inferred)
        self.assertFalse(functions['caller'].raises_inferred)

    def test_compile_time_pass_infers_specialized_function_variant_raises(self):
        compiled = apply_compile_time_pass(parse(access_error_source() + '''
            void fail(comptime i32 value) raises {
                AccessError err;
                err.code = value;
                raise err;
            }

            void caller() raises AccessError {
                fail(3);
            }
        '''), print_handler=None)

        variants = [
            node
            for node in compiled
            if type(node) is FunctionDeclaration and node.name.startswith('fail$comptime$')
        ]
        self.assertEqual(1, len(variants))
        self.assertEqual(['AccessError'], [error.name for error in variants[0].raises])
        validate_runtime_ast(compiled)

    def test_cleanup_lowering_prepares_hir_call_targets(self):
        ast = compile_and_validate(access_error_source() + fail_source() + '''
            void caller() raises AccessError {
                errdefer print(1);
                fail();
            }
        ''')

        lowered = lower_hir_static_cleanups(lower_to_hir(ast))
        caller = next(
            declaration
            for declaration in lowered.declarations
            if isinstance(declaration, HIRFunctionDeclaration)
            and declaration.name == 'caller'
        )
        call = caller.body[0].body[0].expr

        self.assertTrue(lowered)
        self.assertIsInstance(call, HIRCallExpression)
        self.assertEqual('function', call.target.kind)
        self.assertEqual('fail', call.target.name)
        self.assertEqual(['AccessError'], [error.name for error in call.target.raises])

    def test_cleanup_lowering_uses_hir_expression_error_walk(self):
        class SpyLowering(HIRStaticCleanupLoweringPass):
            def __init__(self):
                super().__init__()
                self.hir_expression_types = []

            def _hir_expression_raised_errors(self, expression):
                self.hir_expression_types.append(type(expression).__name__)
                return super()._hir_expression_raised_errors(expression)

        program = lower_to_hir(compile_and_validate(access_error_source() + fail_source() + '''
            i32 value() raises AccessError {
                fail();
                return 1;
            }

            void caller() raises AccessError {
                errdefer print(1);
                i32 y = value();
            }
        '''))

        lowering = SpyLowering()
        lowered = lowering.lower(program)
        caller = next(
            declaration
            for declaration in lowered.declarations
            if isinstance(declaration, HIRFunctionDeclaration)
            and declaration.name == 'caller'
        )

        self.assertIn('HIRCallExpression', lowering.hir_expression_types)
        self.assertIsInstance(caller.body[1], HIRErrorCleanup)
        self.assertIsInstance(caller.body[1].body[0], HIRAssignment)
        self.assertIsInstance(caller.body[1].cleanup[0].body[0], HIRPrint)

    def test_cleanup_lowering_uses_hir_statement_error_walk(self):
        class SpyLowering(HIRStaticCleanupLoweringPass):
            def __init__(self):
                super().__init__()
                self.hir_statement_types = []

            def _hir_statement_raised_errors(self, statement, env):
                self.hir_statement_types.append(type(statement).__name__)
                return super()._hir_statement_raised_errors(statement, env)

        program = lower_to_hir(compile_and_validate(access_error_source() + fail_source() + '''
            void caller() raises AccessError {
                errdefer print(1);
                try {
                    fail();
                } catch AccessError {
                }
            }
        '''))

        lowered = SpyLowering()
        self.assertTrue(lowered.lower(program))
        self.assertIn('HIRExpressionStatement', lowered.hir_statement_types)

    def test_cleanup_lowering_guards_a_raising_constructor(self):
        program = lower_to_hir(compile_and_validate(
            access_error_source() + fail_source() + '''
                struct Resource {
                    init(&out self, i32 marker) raises AccessError {
                        fail();
                    }
                }

                void caller() raises AccessError {
                    errdefer print(1);
                    Resource resource(1);
                }
            '''
        ))

        lowered = lower_hir_static_cleanups(program)
        caller = next(
            declaration
            for declaration in lowered.declarations
            if isinstance(declaration, HIRFunctionDeclaration)
            and declaration.name == 'caller'
        )
        wrapped = caller.body[1]

        self.assertIsInstance(wrapped, HIRErrorCleanup)
        self.assertEqual('Resource.init', wrapped.body[0].expr.target.name)
        self.assertIsInstance(wrapped.cleanup[0].body[0], HIRPrint)

    def test_cleanup_lowering_supports_raising_branch_and_loop_conditions(self):
        program = lower_hir_static_cleanups(lower_to_hir(compile_and_validate(
            access_error_source() + fail_source() + '''
                bool condition() raises AccessError {
                    fail();
                    return true;
                }

                void run() raises AccessError {
                    errdefer print(1);
                    if (condition()) {
                    } elif (condition()) {
                    }
                    while (condition()) {
                    }
                }
            '''
        )))
        run = next(
            declaration
            for declaration in program.declarations
            if isinstance(declaration, HIRFunctionDeclaration)
            and declaration.name == 'run'
        )

        condition_temporaries = [
            statement
            for statement in run.body
            if isinstance(statement, HIRVariableDeclaration)
            and statement.symbol.name.startswith('jack_cleanup_condition_')
        ]
        self.assertEqual(2, len(condition_temporaries))
        self.assertTrue(any(isinstance(statement, HIRIf) for statement in run.body))
        self.assertTrue(any(isinstance(statement, HIRWhile) for statement in run.body))
        self.assertGreaterEqual(
            sum(isinstance(statement, HIRErrorCleanup) for statement in run.body),
            2,
        )

    def test_cleanup_lowering_desugars_effectful_for_headers_in_scoped_block(self):
        program = lower_hir_static_cleanups(lower_to_hir(compile_and_validate(
            access_error_source() + fail_source() + '''
                bool condition() raises AccessError {
                    fail();
                    return true;
                }

                void update() raises AccessError {
                    fail();
                }

                void run() raises AccessError {
                    for (i32 i = 0; condition(); update()) {
                    }
                }
            '''
        )))
        run = next(
            declaration
            for declaration in program.declarations
            if isinstance(declaration, HIRFunctionDeclaration)
            and declaration.name == 'run'
        )

        self.assertEqual(1, len(run.body))
        self.assertIsInstance(run.body[0], HIRBlock)
        block = run.body[0]
        self.assertIsInstance(block.body[0], HIRVariableDeclaration)
        self.assertTrue(any(isinstance(statement, HIRWhile) for statement in block.body))

    def test_parser_reads_rethrow_statements(self):
        ast = parse(access_error_source() + '''
            void caller() raises AccessError {
                try {
                    AccessError err;
                    err.code = 7;
                    raise err;
                } catch AccessError {
                    rethrow;
                }
            }
        ''')

        statement = ast[1].body[0]
        self.assertEqual(Rethrow, type(statement.catches[0].body[0]))

    def test_compile_time_pass_infers_rethrow_from_catch(self):
        compiled = apply_compile_time_pass(parse(access_error_source() + fail_source() + '''
            void caller() raises {
                try {
                    fail();
                } catch AccessError {
                    rethrow;
                }
            }
        '''), print_handler=None)

        functions = {node.name: node for node in compiled if type(node) is FunctionDeclaration}
        self.assertEqual(['AccessError'], [error.name for error in functions['caller'].raises])

    def test_parser_reads_try_catch_statements(self):
        ast = parse(access_error_source() + '''
            void caller() {
                try {
                    AccessError err;
                    err.code = 7;
                    raise err;
                } catch AccessError err {
                    print(err.code);
                } catch AccessError {
                    print(2);
                }
            }
        ''')

        statement = ast[1].body[0]
        self.assertEqual(Try, type(statement))
        self.assertEqual('AccessError', statement.catches[0].error_type.name)
        self.assertEqual('err', statement.catches[0].name)
        self.assertEqual('AccessError', statement.catches[1].error_type.name)
        self.assertIsNone(statement.catches[1].name)

    def test_semantic_accepts_try_catch_at_top_level(self):
        ast = compile_and_validate(access_error_source() + fail_source() + '''
            try {
                fail();
            } catch AccessError {
                print(1);
            }
        ''')

        self.assertTrue(ast)

    def test_semantic_accepts_catch_binding_payload_access(self):
        ast = compile_and_validate(access_error_source() + '''
            void caller() {
                try {
                    AccessError err;
                    err.code = 7;
                    raise err;
                } catch AccessError err {
                    print(err.code);
                }
            }
        ''')

        self.assertTrue(ast)

    def test_compile_time_pass_removes_caught_errors_from_inferred_raises(self):
        compiled = apply_compile_time_pass(parse(access_error_source() + fail_source() + '''
            void caller() raises {
                try {
                    fail();
                } catch AccessError {
                    print(1);
                }
            }
        '''), print_handler=None)

        functions = {node.name: node for node in compiled if type(node) is FunctionDeclaration}
        self.assertEqual([], functions['caller'].raises)
        self.assertFalse(functions['caller'].raises_inferred)

    def test_compile_time_try_catch_can_bind_payload(self):
        messages: list[str] = []
        apply_compile_time_pass(parse(access_error_source() + '''
            comptime try {
                AccessError err;
                err.code = 11;
                raise err;
            } catch AccessError err {
                print(err.code);
            }
        '''), print_handler=messages.append)

        self.assertEqual(['err.code = 11'], messages)

    def test_compile_time_try_catch_can_bind_struct_literal_payload(self):
        messages: list[str] = []
        apply_compile_time_pass(parse(access_error_source() + '''
            comptime try {
                raise AccessError { code = 12 };
            } catch AccessError err {
                print(err.code);
            }
        '''), print_handler=messages.append)

        self.assertEqual(['err.code = 12'], messages)

    def test_interpreter_runs_try_catch_with_payload_binding(self):
        output = io.StringIO()
        with redirect_stdout(output):
            Interpreter().eval(parse(access_error_source() + fail_source(42) + '''
                try {
                    fail();
                    print(1);
                } catch AccessError err {
                    print(err.code);
                }
            '''))

        self.assertEqual('err.code = 42\n', output.getvalue())

    def test_interpreter_runs_try_catch_with_struct_literal_payload_binding(self):
        output = io.StringIO()
        with redirect_stdout(output):
            Interpreter().eval(parse(access_error_source() + fail_literal_source(43) + '''
                try {
                    fail();
                    print(1);
                } catch AccessError err {
                    print(err.code);
                }
            '''))

        self.assertEqual('err.code = 43\n', output.getvalue())


class HandlerReachabilityTests(unittest.TestCase):
    """A handler runs only for errors that reach it from a reachable point in
    its `try` body, and only the first handler for an error runs (D22)."""

    ERRORS = '''
        struct A { }
        struct B { }
        void fail_a() raises A { raise A { }; }
        void fail_b() raises B { raise B { }; }
    '''

    def accepted(self, body: str, raises: str = '') -> None:
        compile_and_validate(f'{self.ERRORS} void f(bool c) {raises} {{ {body} }}')

    def rejected(self, body: str, message: str, raises: str = '') -> SemanticError:
        with self.assertRaisesRegex(SemanticError, message) as caught:
            compile_and_validate(f'{self.ERRORS} void f(bool c) {raises} {{ {body} }}')
        return caught.exception

    def test_each_handler_needs_an_error_from_the_body(self):
        self.accepted('try { fail_a(); fail_b(); } catch A { } catch B { }')
        self.accepted('try { raise A { }; } catch A { }')
        self.rejected('try { fail_a(); } catch A { } catch B { }', 'handler for "B" is unreachable')
        self.rejected('try { print(1); } catch A { }', 'handler for "A" is unreachable')

    def test_the_innermost_handler_receives_the_error(self):
        self.rejected('try { try { fail_a(); } catch A { } } catch A { }',
                      'handler for "A" is unreachable')
        # The function also declares the error, but the handler receives it first.
        self.accepted('try { fail_a(); } catch A { }', raises='raises A')
        # An error the inner handler does not catch reaches the outer one.
        self.accepted('try { try { fail_a(); fail_b(); } catch B { } } catch A { }')

    def test_rethrow_and_handler_bodies_raise_to_the_outer_handler(self):
        self.accepted('try { try { fail_a(); } catch A { rethrow; } } catch A { }')
        self.accepted('try { try { fail_a(); } catch A { fail_b(); } } catch B { }')
        # A handler's own body does not raise into its own `try`.
        self.rejected('try { fail_a(); } catch A { fail_b(); } catch B { }',
                      'handler for "B" is unreachable', raises='raises B')

    def test_only_reachable_points_reach_a_handler(self):
        self.rejected('try { return; fail_a(); } catch A { }', 'handler for "A" is unreachable')
        self.accepted('try { if (c) { return; } fail_a(); } catch A { }')

    def test_comptime_selection_decides_reachability(self):
        self.accepted('try { comptime if (true) { fail_a(); } } catch A { }')
        self.rejected('try { comptime if (false) { fail_a(); } } catch A { }',
                      'handler for "A" is unreachable')

    def test_a_second_handler_for_an_error_is_rejected_at_that_handler(self):
        body = 'try { fail_a(); }\n catch A { }\n catch A { }'
        error = self.rejected(body, 'second handler for "A" can never run')
        source = f'{self.ERRORS} void f(bool c)  {{ {body} }}'
        line = source[:source.rindex('catch A')].count('\n') + 1
        self.assertEqual((line, 2), (error.span.start_line, error.span.start_column))


if __name__ == '__main__':
    unittest.main()
