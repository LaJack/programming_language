"""Which handler receives an error, and that every handler can run (D22).

The static rules are checked by the semantic pass; dispatch runs on the
interpreter and natively at -O0 and -O2, which must print the same thing, and
at comptime.
"""

import unittest

from jack.compile_time_pass import apply_compile_time_pass
from jack.parser import ParseError, parse
from jack.semantic_pass import SemanticError, validate_runtime_ast
from tests.test_array_literals import outputs


def compile_and_validate(source: str):
    return validate_runtime_ast(apply_compile_time_pass(parse(source), print_handler=None))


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


class WiderHandlerTests(unittest.TestCase):
    """`catch A, B { }` handles several errors and `catch { }` every error that
    no earlier handler catches; neither can bind the error."""

    ERRORS = HandlerReachabilityTests.ERRORS

    def accepted(self, body: str, raises: str = '') -> None:
        compile_and_validate(f'{self.ERRORS} void f(bool c) {raises} {{ {body} }}')

    def rejected(self, body: str, message: str, raises: str = '') -> None:
        with self.assertRaisesRegex(SemanticError, message):
            compile_and_validate(f'{self.ERRORS} void f(bool c) {raises} {{ {body} }}')

    def test_every_error_a_handler_lists_must_reach_it(self):
        self.accepted('try { fail_a(); fail_b(); } catch A, B { }')
        self.rejected('try { fail_a(); } catch A, B { }', 'handler for "B" is unreachable')
        self.rejected('try { fail_a(); } catch A, A { }', 'lists "A" twice')
        self.rejected('try { fail_a(); fail_b(); } catch A { } catch B, A { }',
                      'second handler for "A" can never run')

    def test_a_catch_all_is_last_and_receives_an_error(self):
        self.accepted('try { fail_a(); } catch { }')
        self.accepted('try { fail_a(); fail_b(); } catch A { } catch { }')
        self.rejected('try { print(1); } catch { }', 'nothing in the try body raises')
        self.rejected('try { fail_a(); } catch A { } catch { }', 'caught before it')
        self.rejected('try { fail_a(); fail_b(); } catch { } catch A { }',
                      'after a catch-all handler can never run')

    def test_a_catch_all_catches_errors_the_function_does_not_declare(self):
        self.accepted('try { fail_a(); fail_b(); } catch { }')

    def test_rethrow_raises_the_errors_the_handler_received(self):
        self.accepted('try { fail_a(); fail_b(); } catch A, B { rethrow; }', raises='raises A, B')
        self.rejected('try { fail_a(); fail_b(); } catch A, B { rethrow; }',
                      'rethrow may raise "B"', raises='raises A')
        self.accepted('try { fail_a(); fail_b(); } catch { rethrow; }', raises='raises A, B')
        # The catch-all after `catch A` receives only B.
        self.accepted('try { fail_a(); fail_b(); } catch A { } catch { rethrow; }', raises='raises B')

    def test_only_a_handler_for_one_error_binds_it(self):
        with self.assertRaisesRegex(ParseError, 'single error type can bind'):
            parse('struct A { } struct B { } void f() { try { } catch A, B error { } }')

    def test_inference_follows_the_handler_that_receives_each_error(self):
        compiled = apply_compile_time_pass(parse(self.ERRORS + '''
            void relay() raises { try { fail_a(); fail_b(); } catch A { } catch { rethrow; } }
            void quiet() raises { try { fail_a(); fail_b(); } catch { } }
        '''), print_handler=None)
        raises = {node.name: [error.name for error in node.raises]
                  for node in compiled if hasattr(node, 'raises') and hasattr(node, 'body')}
        self.assertEqual(['B'], raises['relay'])
        self.assertEqual([], raises['quiet'])


ERRORS = '''
struct Small { u8 code; }
struct Large { i64 first; i64 second; }
void fail(bool large) raises Small, Large {
    if (large) { raise Large { first = 2, second = 3 }; }
    raise Small { code = 1 };
}
'''


class HandlerDispatchTests(unittest.TestCase):
    maxDiff = None

    def values(self, source):
        return [line.split(' = ')[-1] for line in outputs(self, ERRORS + source)]

    def test_a_handler_for_several_errors_receives_each(self):
        self.assertEqual(['1', '2'], self.values('''
            i32 main(&in str[] arguments) {
                try { fail(false); } catch Small, Large { print(1); }
                try { fail(true); } catch Small, Large { print(2); }
                return 0;
            }
        '''))

    def test_a_catch_all_receives_what_earlier_handlers_do_not(self):
        self.assertEqual(['10', '11'], self.values('''
            void attempt(bool large) {
                try { fail(large); } catch Small { print(10); } catch { print(11); }
            }
            i32 main(&in str[] arguments) {
                attempt(false);
                attempt(true);
                return 0;
            }
        '''))

    def test_rethrow_from_a_catch_all_keeps_the_error(self):
        self.assertEqual(['0', '3'], self.values('''
            void relay() raises Small, Large {
                try { fail(true); } catch { print(0); rethrow; }
            }
            i32 main(&in str[] arguments) {
                try { relay(); } catch Small { } catch Large error { print(error.second); }
                return 0;
            }
        '''))

    def test_an_uncaught_error_runs_the_enclosing_cleanups(self):
        self.assertEqual(['5', '3'], self.values('''
            void relay() raises Large {
                defer print(5);
                try { fail(true); } catch Small { }
            }
            i32 main(&in str[] arguments) {
                try { relay(); } catch Large error { print(error.second); }
                return 0;
            }
        '''))

    def test_comptime_dispatch(self):
        messages: list[str] = []
        apply_compile_time_pass(parse(ERRORS + '''
            comptime {
                try { fail(true); } catch Small { print(10); } catch { print(11); }
                try { fail(false); } catch Small, Large { print(12); }
            }
        '''), print_handler=messages.append)
        self.assertEqual(['11', '12'], [message.split(' = ')[-1] for message in messages])


if __name__ == '__main__':
    unittest.main()
