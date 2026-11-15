"""`&out T` parameters (D16): definite assignment, and releasing partial state with errdefer."""

import unittest

from jack.hir_lowering_pass import compile_to_hir
from jack.parser import ParseError, parse
from jack.semantic_pass import SemanticError
from tests.test_array_literals import outputs


RESOURCES = '''
struct R { i32 id; void deinit(&inout self) { print(self.id); } }
struct Fault { }
void fail(bool really) raises Fault { if (really) { raise Fault { }; } }
R make(i32 id) { return R { id = id }; }
'''


def compile_source(source):
    return compile_to_hir(parse(RESOURCES + source), print_handler=None)


class OutParameterRuleTests(unittest.TestCase):
    def test_accepted(self):
        for source in (
            'struct P { i32 a; i32 b; init(&out self) { self.a = 1; self.b = self.a; } }',
            'struct P { i32 a; init(&out self, bool c) { if (c) { self.a = 1; } else { self.a = 2; } } }',
            'struct P { i32 a; init(&out self, bool c) { if (c) { self.a = 1; return; } self.a = 2; } }',
            'struct P { i32 a; i32 get(&in self) { return self.a; } init(&out self) { self.a = 1; i32 x = self.get(); } }',
            'struct P { i32 a; init(&out self) raises Fault { fail(true); self.a = 1; } }',
            'struct Q { i32 v; init(&out self) { self.v = 1; } } struct P { Q q; init(&out self) { self.q.init(); } }',
            'struct P { MaybeUninit(i32) slot; i32 a; init(&out self) { self.a = 1; } }',
            'struct P { i32[2] c; init(&out self) { self.c = [1, 2]; self.c[0] = 3; } }',
            'void set(&out i32 value) { value = 1; }',
            'void set(&out i32 value) { value = 1; i32 x = value; }',
            'void set(&out R value) { value = make(1); }',
            'void set(&out i32 value) { value = 1; } void f() { i32 x; set(x); i32 y = x; }',
            'void set(&out i32 value) { value = 1; } void forward(&out i32 value) { set(value); }',
            # An assigned place may be passed too: nothing is destroyed (D15).
            'void set(&out i32 value) { value = 1; } void f() { i32 x = 2; set(x); }',
            'void set(&out i32 value) { value = 1; } void f(&inout i32 x) { set(x); }',
            'struct Q { i32 v; init(&out self) { self.v = 1; } } void f() { Q q(); q.init(); }',
            # A slice destination is write-only and carries no duty to assign.
            'void fill(&out u8[] d) { } void f() { u8[2] b = [0; 2]; fill(b[..]); }',
            'void fill(&out u8[] d) { if (len(d) != usize(0)) { d[0] = 1; } }',
        ):
            with self.subTest(source=source):
                compile_source(source)

    def test_rejected(self):
        for source, message in (
            ('struct P { i32 a; init(&inout self) { self.a = 1; } }', 'must declare `&out self`'),
            ('struct P { i32 a; init(&in self) { } }', 'must declare `&out self`'),
            ('struct P { i32 a; init(&out self) { } }', '"self.a" must be initialized'),
            ('struct P { i32 a; init(&out self, bool c) { if (c) { self.a = 1; } } }', '"self.a" must be initialized'),
            ('struct P { i32 a; init(&out self, bool c) { if (c) { return; } self.a = 1; } }', '"self.a" must be initialized'),
            ('struct P { i32 a; init(&out self, bool c) { while (c) { self.a = 1; } } }', '"self.a" must be initialized'),
            ('struct P { i32 a; i32 b; init(&out self) { self.b = self.a; self.a = 1; } }', '"self.a" because it is uninitialized'),
            ('struct P { i32 a; i32 get(&in self) { return self.a; } i32 b; init(&out self) { self.a = 1; self.b = self.get(); } }',
             '"self" because it is partially initialized'),
            ('struct Q { i32 v; } struct P { Q q; init(&out self) { self.q.v = 1; } }', 'initialize it as a whole'),
            ('struct P { i32[2] c; init(&out self) { self.c[0] = 3; } }', 'initialize it as a whole'),
            ('void set(&out i32 value) { }', '"value" must be initialized'),
            ('void set(&out i32 value) { i32 x = value; value = 1; }', '"value" because it is uninitialized'),
            ('void fill(&out u8[] d) { u8 x = d[0]; }', 'write-only'),
            ('void fill(&out u8[] d) { } void f() { u8[2] b; fill(b[..]); }', '"b" because it is uninitialized'),
        ):
            with self.subTest(source=source):
                with self.assertRaisesRegex(SemanticError, message):
                    compile_source(source)

    def test_init_is_not_a_borrow_mode(self):
        for source in ('void f(&init i32 x) { }', 'struct P { i32 a; init(&init self) { } }',
                       '&init i32 x = y;', 'void f() { g(&init x); }', 'view V { init i32 x; }'):
            with self.subTest(source=source):
                with self.assertRaises(ParseError):
                    parse(source)

    def test_sized_out_borrows_are_readable_once_assigned_on_every_backend(self):
        self.assertEqual(["x = 3", "y = 4", "z = 5", "a = 6"], outputs(self, '''
            struct P { i32 a; }
            void fill(&out u8[4] d) { d = [1, 2, 3, 4]; u8 x = d[2]; print(x); }
            i32 main(&in str[] arguments) {
                u8[4] b;
                fill(b);
                u8 y = b[3];
                print(y);
                i32 v = 1;
                &out i32 w = &out v;
                w = 5;
                i32 z = w;
                print(z);
                P p = P { a = 6 };
                &out P q = &out p;
                i32 a = q.a;
                print(a);
                return 0;
            }
        '''))

    def test_callee_reads_the_place_it_assigned(self):
        self.assertEqual(["x = 3", "y = 3"], outputs(self, '''
            struct P { i32 a; init(&out self, i32 a) { self.a = a; i32 b = self.a; } }
            void set(&out i32 value) { value = 3; i32 seen = value; }
            i32 main(&in str[] arguments) {
                i32 x;
                set(x);
                P p(3);
                i32 y = p.a;
                print(x); print(y);
                return 0;
            }
        '''))


class PartialInitializationCleanupTests(unittest.TestCase):
    """Nothing is destroyed implicitly (D15): a raising constructor releases
    what it has already built with `errdefer`."""
    maxDiff = None

    def test_errdefer_releases_fields_built_before_a_raise(self):
        self.assertEqual(
            ["self.id = 1", "91 = 91", "0 = 0", "self.id = 2", "self.id = 1"],
            outputs(self, RESOURCES + '''
                struct Two {
                    R a; R b;
                    init(&out self, bool bad) raises Fault {
                        self.a = make(1);
                        errdefer self.a.deinit();
                        fail(bad);
                        self.b = make(2);
                    }
                    void deinit(&inout self) { self.b.deinit(); self.a.deinit(); }
                }
                void build(bool bad) raises Fault { Two t(bad); defer t.deinit(); print(0); }
                i32 main(&in str[] arguments) {
                    try { build(true); } catch Fault { print(91); }
                    try { build(false); } catch Fault { print(92); }
                    return 0;
                }
            '''))

    def test_a_raising_call_leaves_an_assigned_place_assigned(self):
        self.assertEqual(["x = 7"], outputs(self, RESOURCES + '''
            void set(&out i32 value, bool bad) raises Fault { fail(bad); value = 1; }
            i32 main(&in str[] arguments) {
                i32 x = 7;
                try { set(x, true); } catch Fault { }
                print(x);
                return 0;
            }
        '''))


if __name__ == "__main__":
    unittest.main()
