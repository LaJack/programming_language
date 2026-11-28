"""Catch expressions (D22, E5): `call() catch E => fallback`.

Only a call takes `catch`, and a fallback is a full expression; another arm
follows a comma only when an error name or `_` and then `=>` come next, and in
a match-expression arm a comma ends the arm. The arms handle errors raised
while the call is evaluated, its arguments included, with the rules for
handlers; an arm may also leave with `raise` or `return`. Dispatch runs on the
interpreter and natively at -O0 and -O2, which must print the same thing, and
at comptime.
"""

from pathlib import Path
import tempfile
import unittest

from jack.ast_nodes import CatchExpression, FunctionCall, Return
from jack.compile_time_pass import apply_compile_time_pass
from jack.jack_emit_pass import emit_jack
from jack.lsp_analysis import ProjectAnalyzer
from jack.parser import ParseError, parse
from jack.semantic_pass import SemanticError, validate_runtime_ast
from tests.test_array_literals import outputs


ERRORS = '''
struct A { i32 code; }
struct B { }
i32 fa(i32 v) raises A { if (v > 0) { raise A { code = v }; } return 5; }
i32 fab(i32 v) raises A, B { if (v > 5) { raise B { }; } return fa(v); }
void fv(bool fail) raises A { if (fail) { raise A { code = 1 }; } }
void note() { }
errors S { A, B }
'''


def compile_and_validate(source: str):
    return validate_runtime_ast(apply_compile_time_pass(parse(source), print_handler=None))


def body_of(source: str):
    return parse(source)[0].body


class CatchExpressionParsingTests(unittest.TestCase):
    def test_catch_binds_to_the_call_and_the_fallback_runs_to_the_end(self):
        declaration = body_of('void f() { i32 x = 1 + g() catch E => 2 + 3; }')[0]
        call = declaration.expr.right
        self.assertIs(CatchExpression, type(call))
        self.assertEqual('+', call.arms[0].value.operator)

    def test_an_arm_after_a_comma_needs_a_name_and_an_arrow(self):
        call = body_of('void f() { h(g() catch E => 0, 2); }')[0]
        self.assertEqual(2, len(call.parameters))
        catch = body_of('void f() { h(g() catch E => 0, F, G => 1, H e => 2, _ => 3); }')[0].parameters[0]
        self.assertEqual([['E'], ['F', 'G'], ['H'], []],
                         [[error.name for error in arm.error_types] for arm in catch.arms])
        self.assertEqual('e', catch.arms[2].name)

    def test_a_comma_ends_a_match_expression_arm(self):
        match = body_of('i32 f(U u) { return match (u) { .a => g() catch E => 0, _ => 1, }; }')[0].expr
        self.assertEqual(1, len(match.arms[0].expr.arms))
        self.assertEqual(2, len(match.arms))
        match = body_of(
            'i32 f(U u) { return match (u) { .a => (g() catch E => 0, _ => 2), _ => 1, }; }'
        )[0].expr
        self.assertEqual(2, len(match.arms[0].expr.arms))

    def test_an_arm_may_leave_with_raise_or_return(self):
        catch = body_of('i32 f() { return g() catch E => return 1, F => raise G { }; }')[0].expr
        self.assertIs(Return, type(catch.arms[0].body[0]))
        self.assertIsNone(catch.arms[0].value)

    def test_only_a_call_takes_catch(self):
        with self.assertRaisesRegex(ParseError, 'Only a call can take catch'):
            parse('void f() { x.y catch E => 0; }')
        with self.assertRaisesRegex(ParseError, 'single error type can bind'):
            parse('void f() { g() catch E, F e => 0; }')

    def test_a_catch_expression_is_also_a_statement(self):
        self.assertIs(CatchExpression, type(body_of('void f() { g() catch E => h(); }')[0]))
        self.assertIs(FunctionCall, type(body_of('void f() { g(); }')[0]))

    def test_the_emitter_parenthesizes_nested_catch_expressions(self):
        source = ('i32 f(U u) { i32 x = 1 + g() catch E => 0, _ => 3; h(g() catch E => 0, 2); '
                  'g() catch E => raise F { }; return match (u) { .a => (g() catch E => 0, _ => 2), '
                  '_ => 1, }; }')
        emitted = emit_jack(parse(source))
        self.assertIn('i32 x = 1 + (g() catch E => 0, _ => 3);', emitted)
        self.assertIn('g() catch E => raise F {};', emitted)
        self.assertEqual(emitted, emit_jack(parse(emitted)))


class CatchExpressionRuleTests(unittest.TestCase):
    def accepted(self, body: str, signature: str = 'i32 g(i32 v)') -> None:
        compile_and_validate(f'{ERRORS} {signature} {{ {body} }}')

    def rejected(self, body: str, message: str, signature: str = 'i32 g(i32 v)') -> None:
        with self.assertRaisesRegex(SemanticError, message):
            compile_and_validate(f'{ERRORS} {signature} {{ {body} }}')

    def test_the_fallback_converts_to_the_call_type(self):
        self.accepted('return fa(v) catch A => 0;')
        self.accepted('u8 x = u8(fa(v) catch A => 0); return 1;')
        self.rejected('return fa(v) catch A => true;', 'catch fallback of type "i32"')
        self.accepted('fv(true) catch A => note(); return 0;')
        self.rejected('fv(true) catch A => 1; return 0;', 'call with no value')

    def test_the_arms_follow_the_handler_rules(self):
        self.accepted('return fab(v) catch A => 0, B => 1;')
        self.accepted('return fab(v) catch S => 0;')
        self.accepted('return fab(v) catch A => 0, _ => 1;')
        self.rejected('return fa(v) catch A => 0, B => 1;', 'handler for "B" is unreachable')
        self.rejected('return fa(v) catch A => 0, A => 1;', 'second handler for "A"')
        self.rejected('return fab(v) catch _ => 0, A => 1;', 'after a catch-all')
        self.rejected('return fab(v) catch A => 0;', 'may raise "B"')
        self.rejected('return fa(v) catch S e => 0;', 'single error type can bind')

    def test_arguments_are_part_of_the_call(self):
        self.accepted('return fa(fa(v)) catch A => 0;')

    def test_an_arm_raises_to_the_enclosing_handlers_and_returns_from_the_function(self):
        self.accepted('return fa(v) catch A => raise B { };', signature='i32 g(i32 v) raises B')
        self.rejected('return fa(v) catch A => raise B { };', 'may raise "B"')
        self.accepted('i32 x = fa(v) catch A => return 9; return x;')
        with self.assertRaisesRegex(SemanticError, 'Return statement outside of function'):
            compile_and_validate(ERRORS + 'i32 x = fa(1) catch A => return 1;')

    def test_an_arm_starts_from_the_state_at_the_call(self):
        self.rejected('i32 x; i32 y = fa(v) catch A => x; return y;', '"x" because it is uninitialized')
        self.accepted('i32 x; i32 y = fa(v) catch A => return 0; x = y; return x;')

    def test_inference_follows_the_arms(self):
        compiled = apply_compile_time_pass(parse(ERRORS + '''
            i32 relay(i32 v) raises { return fab(v) catch A => 0, B => raise A { code = 1 }; }
            i32 quiet(i32 v) raises { return fab(v) catch _ => 0; }
        '''), print_handler=None)
        raises = {node.name: [error.name for error in node.raises]
                  for node in compiled if getattr(node, 'name', None) in {'relay', 'quiet'}}
        self.assertEqual({'relay': ['A'], 'quiet': []}, raises)


class CatchExpressionDispatchTests(unittest.TestCase):
    maxDiff = None

    def test_every_backend_agrees(self):
        self.assertEqual(['5', '3', '21', '2', '1', '100', '9', '100', '6', '77', '5', '4'], [
            line.split(' = ')[-1] for line in outputs(self, ERRORS + '''
                i32 relay(i32 v) raises B { return fa(v) catch A => raise B { }; }
                i32 back(i32 v) { defer print(100); i32 x = fa(v) catch A => return 9; return x + 1; }
                i32 nested(i32 v) { return fa(fa(v) catch A => 0) catch A error => error.code; }
                i32 main(&in str[] arguments) {
                    print(fa(0) catch A => 1);
                    print(fa(3) catch A error => error.code);
                    print(1 + fa(3) catch A => 10 * 2);
                    print(fab(7) catch A => 1, B => 2);
                    print(fab(2) catch A => 1, _ => 2);
                    print(back(1));
                    print(back(0));
                    try { relay(1); } catch B { print(77); }
                    print(nested(4));
                    print(fa(fa(1)) catch S => 4);
                    return 0;
                }
            ''')])

    def test_comptime_dispatch(self):
        messages: list[str] = []
        apply_compile_time_pass(parse(ERRORS + '''
            i32 back(i32 v) { i32 x = fa(v) catch A => return 9; return x + 1; }
            comptime {
                print(fa(3) catch A error => error.code);
                print(fab(7) catch A => 1, _ => 2);
                print(back(1));
            }
        '''), print_handler=messages.append)
        self.assertEqual(['3', '2', '9'], [message.split(' = ')[-1] for message in messages])


class CatchExpressionEditorTests(unittest.TestCase):
    def test_the_editor_declares_arm_bindings(self):
        with tempfile.TemporaryDirectory() as directory:
            entry = Path(directory) / 'main.jack'
            entry.write_text('module app;\n' + ERRORS + '''
                i32 g(i32 v) { return fa(v) catch A error => error.code; }
            ''')
            analysis = ProjectAnalyzer([Path(directory)]).analyze(entry.resolve())
        self.assertEqual([], [item.message for item in analysis.diagnostics])
        binding = next(symbol for symbol in analysis.model.symbols.values() if symbol.name == 'error')
        self.assertEqual('catch A error', binding.signature)
        self.assertEqual(1, len([occurrence for occurrence in analysis.model.occurrences
                                 if occurrence.symbol_id == binding.id and not occurrence.declaration]))


if __name__ == '__main__':
    unittest.main()
