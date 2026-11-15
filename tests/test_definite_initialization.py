"""Declarations without an initializer, and writes that replace a value."""

import unittest

from jack.hir_lowering_pass import compile_to_hir
from jack.parser import parse
from jack.semantic_pass import SemanticError
from tests.test_array_literals import outputs


RESOURCES = '''
struct R { i32 id; void deinit(&inout self) { print(self.id); } }
struct Pair { R left; R right; }
struct Point { i32 x; i32 y; }
struct Fault { }
union Choice { first; second(i32 value); }
void fail(bool really) raises Fault { if (really) { raise Fault { }; } }
struct Other { }
void fail_other(bool really) raises Other { if (really) { raise Other { }; } }
void set_or_fail(&out i32 value, bool really) raises Fault { fail(really); value = 1; }
bool check(&out i32 value) { value = 1; return true; }
R make(i32 id) { return R { id = id }; }
void consume(R r) { }
void set(&out i32 value) { value = 1; }
void fill(&out R value) { value = make(1); }
void change(&inout i32 value) { value = value + 1; }
'''


def compile_source(source):
    return compile_to_hir(parse(RESOURCES + source), print_handler=None)


class DefiniteInitializationRuleTests(unittest.TestCase):
    def test_accepted(self):
        for body in (
            'i32 x; x = 1; i32 y = x;',
            'i32 x; if (c) { x = 1; } else { x = 2; } i32 y = x;',
            'i32 x; if (c) { x = 1; } else { return; } i32 y = x;',
            'i32 x; if (c) { x = 1; } else { raise Fault { }; } i32 y = x;',
            'i32 x; try { fail(c); x = 1; } catch Fault { x = 2; } i32 y = x;',
            'i32 x; try { fail(c); x = 1; } catch Fault { return; } i32 y = x;',
            'i32 x; try { x = 1; fail(c); } catch Fault { i32 y = x; }',
            'i32 x; try { x = 1; fail(c); x = 2; fail(c); } catch Fault { i32 y = x; }',
            'i32 x; try { set_or_fail(x, c); i32 y = x; } catch Fault { x = 2; } i32 z = x;',
            'i32 x; try { x = 1; try { fail(c); } catch Fault { rethrow; } } catch Fault { } i32 y = x;',
            # `&&` and `||` evaluate their right operand on one outcome of the left.
            'i32 x; if (c && check(x)) { i32 y = x; }',
            'i32 x; if (c || check(x)) { } else { i32 y = x; }',
            'i32 x; while (c && check(x)) { i32 y = x; }',
            'i32 x; if (check(x)) { } elif (c) { i32 y = x; }',
            'i32 x; if (c && check(x)) { } else { return; } i32 y = x;',
            # Only the error a handler catches reaches it.
            'i32 x; try { try { fail(c); } catch Fault { x = 1; return; } x = 2; fail(c); } catch Fault { i32 y = x; }',
            'i32 x; try { fail_other(c); x = 1; fail(c); } catch Fault { i32 y = x; } catch Other { return; }',
            'Choice k = Choice.first; i32 x; match (&in k) { .first { x = 1; } .second(v) { x = v; } } i32 y = x;',
            'Point p; p.x = 1; p.y = 2; Point q = p;',
            'Point p; p.x = 1; i32 y = p.x;',
            # Nothing is destroyed (D15), so any struct can be built field by field.
            'R r; r.id = 1; i32 y = r.id;',
            'i32 x; set(x); i32 y = x;',
            # An `&out` argument may be assigned already or only on some paths (D16).
            'i32 x = 0; set(x); change(x);',
            'i32 x; if (c) { x = 1; } set(x); i32 y = x;',
            'R r = make(1); fill(r);',
            'u8[2] b = [0; 2]; usize i = usize(0); b[i] = 1;',
            'while (c) { i32 x; x = 1; }',
        ):
            with self.subTest(body=body):
                compile_source(f'void f(bool c) raises Fault, Other {{ {body} }}')

    def test_rejected(self):
        for body, message in (
            ('i32 x; i32 y = x;', '"x" because it is uninitialized'),
            ('str x; print(x);', '"x" because it is uninitialized'),
            ('i32 x; if (c) { x = 1; } i32 y = x;', '"x" because it is possibly uninitialized'),
            ('i32 x; while (c) { x = 1; } i32 y = x;', '"x" because it is possibly uninitialized'),
            ('i32 x; try { fail(c); x = 1; } catch Fault { } i32 y = x;', 'possibly uninitialized'),
            # A handler starts from the states at the points that raise its error.
            ('i32 x; try { fail(c); x = 1; } catch Fault { i32 y = x; }', '"x" because it is uninitialized'),
            ('i32 x; try { fail(c); x = 1; fail(c); } catch Fault { i32 y = x; }', 'possibly uninitialized'),
            ('i32 x; try { set_or_fail(x, c); } catch Fault { i32 y = x; }', '"x" because it is uninitialized'),
            ('i32 x; try { x = 1; } catch Fault { i32 y = x; }', '"x" because it is uninitialized'),
            ('i32 x; bool b = c && check(x); i32 y = x;', 'possibly uninitialized'),
            ('i32 x; if (c || check(x)) { i32 y = x; }', 'possibly uninitialized'),
            ('i32 x; if (c && check(x)) { } i32 y = x;', 'possibly uninitialized'),
            ('i32 x; while (c || check(x)) { } i32 y = x;', 'possibly uninitialized'),
            # An error an inner handler does not catch reaches the outer one.
            ('i32 x; try { try { fail(c); } catch Other { } x = 1; fail(c); } catch Fault { i32 y = x; }',
             'possibly uninitialized'),
            ('i32 x; try { try { fail(c); } catch Fault { rethrow; } x = 1; } catch Fault { } i32 y = x;',
             'possibly uninitialized'),
            ('u8[2] b; b[0] = 1;', 'initialize it as a whole'),
            ('u8[2] b; usize i = usize(0); u8 x = b[i];', '"b" because it is uninitialized'),
            ('u8[2] b; u8 x = b[0];', '"b" because it is uninitialized'),
            ('Point p; i32 y = p.x;', '"p.x" because it is uninitialized'),
            ('Point p; p.x = 1; Point q = p;', '"p" because it is partially initialized'),
            ('i32 x; change(x);', '"x" because it is uninitialized'),
            ('i32 x; &in i32 b = &in x;', '"x" because it is uninitialized'),
        ):
            with self.subTest(body=body):
                with self.assertRaisesRegex(SemanticError, message):
                    compile_source(f'void f(bool c) raises Fault, Other {{ {body} }}')

    def test_globals_need_an_initializer(self):
        for source in ('i32 g;', 'u8[4] g;', 'Point g;', 'R g;'):
            with self.subTest(source=source):
                with self.assertRaisesRegex(SemanticError, 'Global "g" needs an initializer'):
                    compile_source(source)
        compile_source('i32 g = 1; Point p = Point { x = 1, y = 2 }; '
                       'struct Q { i32 v; init(&out self) { self.v = 1; } } Q q(); MaybeUninit(i32) slot;')

    def test_constructor_reassigns_an_assigned_value(self):
        self.assertEqual(["q.v = 2"], outputs(self, '''
            struct Q { i32 v; init(&out self, i32 v) { self.v = v; } }
            i32 main(&in str[] arguments) {
                Q q(1);
                q.init(2);
                print(q.v);
                return 0;
            }
        '''))


class WritesTests(unittest.TestCase):
    """A write replaces a value; nothing is destroyed (D15)."""
    maxDiff = None

    def test_dynamic_index_expression_runs_once(self):
        self.assertEqual(["i = 1", "<expr> = 1", "<expr> = 3"], outputs(self, RESOURCES + '''
            usize pick() { i32 i = 1; print(i); return usize(1); }
            i32 main(&in str[] arguments) {
                R[2] a = [make(1), make(2)];
                a[pick()] = make(3);
                print(a[0].id); print(a[1].id);
                return 0;
            }
        '''))

    def test_new_value_is_computed_from_the_old_one(self):
        self.assertEqual(["old.id = 1", "r.id = 2"], outputs(self, RESOURCES + '''
            R next(&in R old) { print(old.id); return make(old.id + 1); }
            void advance(&inout R target) { target = next(target); }
            i32 main(&in str[] arguments) {
                R r = make(1);
                advance(r);
                print(r.id);
                return 0;
            }
        '''))

    def test_raising_new_value_keeps_the_old_one(self):
        self.assertEqual(["91 = 91", "r.id = 1"], outputs(self, RESOURCES + '''
            R failing() raises Fault { raise Fault { }; }
            void attempt(&inout R target) raises Fault { target = failing(); }
            i32 main(&in str[] arguments) {
                R r = make(1);
                try { attempt(r); } catch Fault { print(91); }
                print(r.id);
                return 0;
            }
        '''))

    def test_writes_through_pointers_and_borrows_replace_the_value(self):
        self.assertEqual(["r.id = 2", "p.left.id = 3", "<expr> = 4"], outputs(self, RESOURCES + '''
            void replace_left(&inout Pair pair) { pair.left = make(3); }
            void put(&inout R[] values) { values[0] = make(4); }
            i32 main(&in str[] arguments) {
                R r = make(1);
                *inout R pointer = raw(&inout r);
                unsafe { *pointer = make(2); }
                print(r.id);
                Pair p = Pair { left = make(1), right = make(2) };
                replace_left(p);
                print(p.left.id);
                R[2] a = [make(1), make(2)];
                put(a[0..2]);
                print(a[0].id);
                return 0;
            }
        '''))

    def test_whole_array_assignment_through_a_borrow(self):
        self.assertEqual(["x = 3", "y = 4"], outputs(self, RESOURCES + '''
            void store(&inout i32[2] target) { i32[2] fresh = [3, 4]; target = fresh; }
            i32 main(&in str[] arguments) {
                i32[2] a = [1, 2];
                store(a);
                i32 x = a[0]; i32 y = a[1];
                print(x); print(y);
                return 0;
            }
        '''))


if __name__ == "__main__":
    unittest.main()
