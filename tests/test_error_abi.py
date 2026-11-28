"""Errors travel in a payload sized to each function's own error set (D22, E1).

Every program runs on the interpreter and natively at -O0 and -O2, and must
print the same thing, so each conversion between payload layouts (raise,
propagation to a larger set, a local handler slot, a bound handler variable,
`rethrow` and `errdefer`) is checked against the reference executor.
"""

import unittest

from tests.test_array_literals import outputs


ERRORS = '''
struct Small { u8 code; }
struct Large { i64 first; i64 second; }
union Choice { none; some(i32 value); }
'''


def values(test, source):
    return [line.split(' = ')[-1] for line in outputs(test, ERRORS + source)]


class ErrorPayloadTests(unittest.TestCase):
    maxDiff = None

    def test_a_small_error_crosses_a_function_with_a_larger_set(self):
        self.assertEqual(['7', '9'], values(self, '''
            void small() raises Small { raise Small { code = 7 }; }
            void either(bool large) raises Small, Large {
                if (large) { raise Large { first = 1, second = 9 }; }
                small();
            }
            i32 main(&in str[] arguments) {
                try { either(false); } catch Small error { print(error.code); } catch Large { }
                try { either(true); } catch Small { } catch Large error { print(error.second); }
                return 0;
            }
        '''))

    def test_rethrow_and_errdefer_keep_the_payload(self):
        # `cleaned` prints 3 from its errdefer each time; `relay` prints 0 and
        # rethrows; the handlers print the payload that reached them.
        self.assertEqual(['3', '0', '11', '3', '12'], values(self, '''
            void fail(i64 second) raises Large { raise Large { first = 10, second = second }; }
            void cleaned() raises Large {
                errdefer print(3);
                fail(12);
            }
            void relay() raises Large {
                try { fail(11); } catch Large error { print(0); rethrow; }
            }
            i32 main(&in str[] arguments) {
                try { cleaned(); } catch Large { }
                try { relay(); } catch Large error { print(error.second); }
                try { cleaned(); } catch Large error { print(error.second); }
                return 0;
            }
        '''))

    def test_union_errors_keep_their_variant(self):
        self.assertEqual(['5'], values(self, '''
            i32 pick() raises Choice, Small { raise Choice.some(5); }
            i32 main(&in str[] arguments) {
                try { print(pick()); }
                catch Choice error {
                    match (error) { .some(value) { print(value); } .none { } }
                }
                catch Small { }
                return 0;
            }
        '''))


if __name__ == '__main__':
    unittest.main()
