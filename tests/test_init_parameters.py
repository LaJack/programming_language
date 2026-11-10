"""`&init T` parameters: definite assignment, and releasing partial state with errdefer."""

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


class InitParameterRuleTests(unittest.TestCase):
    def test_accepted(self):
        for source in (
            'struct P { i32 a; i32 b; init(&init self) { self.a = 1; self.b = self.a; } }',
            'struct P { i32 a; init(&init self, bool c) { if (c) { self.a = 1; } else { self.a = 2; } } }',
            'struct P { i32 a; init(&init self, bool c) { if (c) { self.a = 1; return; } self.a = 2; } }',
            'struct P { i32 a; i32 get(&in self) { return self.a; } init(&init self) { self.a = 1; i32 x = self.get(); } }',
            'struct P { i32 a; init(&init self) raises Fault { fail(true); self.a = 1; } }',
            'struct Q { i32 v; init(&init self) { self.v = 1; } } struct P { Q q; init(&init self) { self.q.init(); } }',
            'struct P { MaybeUninit(i32) slot; i32 a; init(&init self) { self.a = 1; } }',
            'struct P { i32[2] c; init(&init self) { self.c = [1, 2]; self.c[0] = 3; } }',
            'void set(&init i32 value) { value = 1; }',
            'void set(&init i32 value) { value = 1; i32 x = value; }',
            'void set(&init R value) { value = make(1); }',
            'void set(&init i32 value) { value = 1; } void f() { i32 x; set(x); }',
            'void set(&init i32 value) { value = 1; } void forward(&init i32 value) { set(value); }',
        ):
            with self.subTest(source=source):
                compile_source(source)

    def test_rejected(self):
        for source, message in (
            ('struct P { i32 a; init(&inout self) { self.a = 1; } }', 'must declare `&init self`'),
            ('struct P { i32 a; init(&out self) { self.a = 1; } }', 'must declare `&init self`'),
            ('struct P { i32 a; init(&init self) { } }', '"self.a" must be initialized'),
            ('struct P { i32 a; init(&init self, bool c) { if (c) { self.a = 1; } } }', '"self.a" must be initialized'),
            ('struct P { i32 a; init(&init self, bool c) { if (c) { return; } self.a = 1; } }', '"self.a" must be initialized'),
            ('struct P { i32 a; init(&init self, bool c) { while (c) { self.a = 1; } } }', '"self.a" must be initialized'),
            ('struct P { i32 a; i32 b; init(&init self) { self.b = self.a; self.a = 1; } }', '"self.a" because it is uninitialized'),
            ('struct P { i32 a; i32 get(&in self) { return self.a; } i32 b; init(&init self) { self.a = 1; self.b = self.get(); } }',
             '"self" because it is partially initialized'),
            ('struct Q { i32 v; } struct P { Q q; init(&init self) { self.q.v = 1; } }', 'initialize it as a whole'),
            ('struct P { i32[2] c; init(&init self) { self.c[0] = 3; } }', 'initialize it as a whole'),
            ('struct P { R r; init(&init self) { self.r = make(1); R taken = move self.r; } }', '"self.r" must be initialized'),
            ('void set(&init i32 value) { }', '"value" must be initialized'),
            ('void set(&init i32 value) { i32 x = value; value = 1; }', '"value" because it is uninitialized'),
            ('void set(&init i32 value) { value = 1; } void f(&inout i32 x) { set(x); }', 'requires an owned place'),
            ('void set(&init i32 value) { value = 1; } i32 get() { return 1; } void f() { set(get()); }', 'requires an owned place'),
        ):
            with self.subTest(source=source):
                with self.assertRaisesRegex(SemanticError, message):
                    compile_source(source)

    def test_only_parameters_can_use_init_mode(self):
        for source in ('&init i32 x = y;', 'struct P { &init i32 x; }', '&init i32 f() { }',
                       'void f() { g(&init x); }', 'view V { init i32 x; }'):
            with self.subTest(source=source):
                with self.assertRaises(ParseError):
                    parse(source)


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
                    init(&init self, bool bad) raises Fault {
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


if __name__ == "__main__":
    unittest.main()
