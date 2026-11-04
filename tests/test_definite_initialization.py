"""Declarations without an initializer, and writes that replace a live value."""

import unittest

from jack.hir_lowering_pass import compile_to_hir
from jack.parser import parse
from jack.semantic_pass import SemanticError
from tests.test_array_literals import outputs


RESOURCES = '''
struct R { i32 id; deinit(move self) { print(self.id); } }
struct Pair { R left; R right; }
struct Point { i32 x; i32 y; }
struct Fault { }
union Choice { first; second(i32 value); }
void fail(bool really) raises Fault { if (really) { raise Fault { }; } }
R make(i32 id) { return R { id = id }; }
void consume(move R r) { }
void set(&init i32 value) { value = 1; }
void fill(&init R value) { value = make(1); }
void update(&out i32 value) { value = 1; }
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
            'Choice k = Choice.first; i32 x; match (&in k) { .first { x = 1; } .second(v) { x = v; } } i32 y = x;',
            'Point p; p.x = 1; p.y = 2; Point q = p;',
            'Point p; p.x = 1; i32 y = p.x;',
            'R r = make(1); consume(r); fill(r);',
            'i32 x; set(x); i32 y = x;',
            'i32 x = 0; update(x); change(x);',
            'u8[2] b = [0; 2]; usize i = usize(0); b[i] = 1;',
            'while (c) { i32 x; x = 1; }',
        ):
            with self.subTest(body=body):
                compile_source(f'void f(bool c) raises Fault {{ {body} }}')

    def test_rejected(self):
        for body, message in (
            ('i32 x; i32 y = x;', '"x" because it is uninitialized'),
            ('str x; print(x);', '"x" because it is uninitialized'),
            ('i32 x; if (c) { x = 1; } i32 y = x;', '"x" because it is possibly uninitialized'),
            ('i32 x; while (c) { x = 1; } i32 y = x;', '"x" because it is possibly uninitialized'),
            ('i32 x; try { fail(c); x = 1; } catch Fault { } i32 y = x;', 'possibly uninitialized'),
            ('i32 x; try { x = 1; fail(c); } catch Fault { i32 y = x; }', 'possibly uninitialized'),
            ('u8[2] b; b[0] = 1;', 'initialize it as a whole'),
            ('u8[2] b; usize i = usize(0); u8 x = b[i];', '"b" because it is uninitialized'),
            ('u8[2] b; u8 x = b[0];', '"b" because it is uninitialized'),
            ('Point p; i32 y = p.x;', '"p.x" because it is uninitialized'),
            ('Point p; p.x = 1; Point q = p;', '"p" because it is partially initialized'),
            ('R r; r.id = 1;', 'initialize it as a whole'),
            ('i32 x; update(x);', '"x" because it is uninitialized'),
            ('i32 x; change(x);', '"x" because it is uninitialized'),
            ('i32 x; &in i32 b = &in x;', '"x" because it is uninitialized'),
            ('i32 x = 0; set(x);', 'requires "x" to be uninitialized'),
            ('i32 x; if (c) { x = 1; } set(x);', 'requires "x" to be uninitialized'),
            ('R r = make(1); fill(r);', 'requires "r" to be uninitialized'),
            ('R[2] a = [make(1), make(2)]; R t = move a[0]; usize i = usize(1); a[i] = make(3);', 'partially moved'),
        ):
            with self.subTest(body=body):
                with self.assertRaisesRegex(SemanticError, message):
                    compile_source(f'void f(bool c) raises Fault {{ {body} }}')

    def test_globals_need_an_initializer(self):
        for source in ('i32 g;', 'u8[4] g;', 'Point g;', 'R g;'):
            with self.subTest(source=source):
                with self.assertRaisesRegex(SemanticError, 'Global "g" needs an initializer'):
                    compile_source(source)
        compile_source('i32 g = 1; Point p = Point { x = 1, y = 2 }; '
                       'struct Q { i32 v; init(&init self) { self.v = 1; } } Q q(); MaybeUninit(i32) slot;')

    def test_constructor_on_a_live_value_is_rejected(self):
        with self.assertRaisesRegex(SemanticError, 'requires "q" to be uninitialized'):
            compile_source('struct Q { i32 v; init(&init self) { self.v = 1; } } '
                           'void f() { Q q(); q.init(); }')


class UninitializedStorageTests(unittest.TestCase):
    maxDiff = None

    def test_nothing_is_destroyed_without_a_value(self):
        self.assertEqual(["0 = 0"], outputs(self, RESOURCES + '''
            i32 main(&in str[] arguments) { R r; print(0); return 0; }
        '''))

    def test_conditionally_assigned_values_are_destroyed_when_assigned(self):
        self.assertEqual(["self.id = 1", "99 = 99"], outputs(self, RESOURCES + '''
            void one(bool c) { R r; if (c) { r = make(1); } }
            i32 main(&in str[] arguments) { one(true); one(false); print(99); return 0; }
        '''))

    def test_fields_assigned_one_by_one_are_destroyed_singly(self):
        self.assertEqual(["self.id = 2", "99 = 99", "self.id = 4", "self.id = 3"], outputs(self, RESOURCES + '''
            void partial() { Pair p; p.right = make(2); }
            void whole() { Pair p; p.left = make(3); p.right = make(4); }
            i32 main(&in str[] arguments) { partial(); print(99); whole(); return 0; }
        '''))

    def test_raising_between_fields_destroys_those_assigned(self):
        self.assertEqual(["self.id = 1", "91 = 91"], outputs(self, RESOURCES + '''
            void build() raises Fault { Pair p; p.left = make(1); fail(true); p.right = make(2); }
            i32 main(&in str[] arguments) {
                try { build(); } catch Fault { print(91); }
                return 0;
            }
        '''))

    def test_init_call_on_moved_place_starts_a_new_value(self):
        self.assertEqual(["self.id = 1", "99 = 99", "self.id = 2"], outputs(self, RESOURCES + '''
            void refill(&init R target) { target = make(2); }
            i32 main(&in str[] arguments) {
                R r = make(1);
                consume(r);
                print(99);
                refill(r);
                return 0;
            }
        '''))


class ReplacingLiveValuesTests(unittest.TestCase):
    maxDiff = None

    def test_write_through_inout_and_out_destroys_the_old_value(self):
        self.assertEqual([
            "self.id = 1", "self.id = 2", "99 = 99", "self.id = 3", "self.id = 4",
        ], outputs(self, RESOURCES + '''
            void through_inout(&inout R target) { target = make(3); }
            void through_out(&out R target) { target = make(4); }
            i32 main(&in str[] arguments) {
                R r = make(1);
                through_inout(r);
                consume(make(2));
                print(99);
                through_out(r);
                return 0;
            }
        '''))

    def test_field_write_through_a_borrow_destroys_the_old_field(self):
        self.assertEqual(["self.id = 1", "99 = 99", "self.id = 2", "self.id = 3"], outputs(self, RESOURCES + '''
            void replace_left(&inout Pair pair) { pair.left = make(3); }
            i32 main(&in str[] arguments) {
                Pair p = Pair { left = make(1), right = make(2) };
                replace_left(p);
                print(99);
                return 0;
            }
        '''))

    def test_dynamic_index_destroys_the_replaced_element(self):
        self.assertEqual(["self.id = 2", "99 = 99", "self.id = 3", "self.id = 1"], outputs(self, RESOURCES + '''
            i32 main(&in str[] arguments) {
                R[2] a = [make(1), make(2)];
                usize i = usize(1);
                a[i] = make(3);
                print(99);
                return 0;
            }
        '''))

    def test_dynamic_index_expression_runs_once(self):
        self.assertEqual(["i = 1", "self.id = 2", "self.id = 3", "self.id = 1"], outputs(self, RESOURCES + '''
            usize pick() { i32 i = 1; print(i); return usize(1); }
            i32 main(&in str[] arguments) {
                R[2] a = [make(1), make(2)];
                a[pick()] = make(3);
                return 0;
            }
        '''))

    def test_slice_element_write_destroys_the_old_element(self):
        self.assertEqual(["self.id = 1", "99 = 99", "self.id = 2", "self.id = 3"], outputs(self, RESOURCES + '''
            void put(&inout R[] values) { values[0] = make(3); }
            i32 main(&in str[] arguments) {
                R[2] a = [make(1), make(2)];
                put(a[0..2]);
                print(99);
                return 0;
            }
        '''))

    def test_new_value_is_evaluated_before_the_old_one_is_destroyed(self):
        self.assertEqual(["old.id = 1", "self.id = 1", "99 = 99", "self.id = 2"], outputs(self, RESOURCES + '''
            R next(&in R old) { print(old.id); return make(old.id + 1); }
            void advance(&inout R target) { target = next(target); }
            i32 main(&in str[] arguments) {
                R r = make(1);
                advance(r);
                print(99);
                return 0;
            }
        '''))

    def test_raising_new_value_keeps_the_old_one(self):
        self.assertEqual(["91 = 91", "self.id = 1"], outputs(self, RESOURCES + '''
            R failing() raises Fault { raise Fault { }; }
            void attempt(&inout R target) raises Fault { target = failing(); }
            i32 main(&in str[] arguments) {
                R r = make(1);
                try { attempt(r); } catch Fault { print(91); }
                return 0;
            }
        '''))

    def test_part_moved_out_of_inout_self_is_not_destroyed_on_reassignment(self):
        self.assertEqual(["self.id = 1", "99 = 99", "self.id = 2", "self.id = 3"], outputs(self, RESOURCES + '''
            struct Holder {
                R a; R b;
                void swap_in(&inout self) { R old = move self.a; self.a = make(3); }
            }
            i32 main(&in str[] arguments) {
                Holder h = Holder { a = make(1), b = make(2) };
                h.swap_in();
                print(99);
                return 0;
            }
        '''))

    def test_raw_pointer_write_does_not_destroy(self):
        self.assertEqual(["self.id = 2"], outputs(self, RESOURCES + '''
            i32 main(&in str[] arguments) {
                R r = make(1);
                *inout R pointer = raw(&inout r);
                unsafe { *pointer = make(2); }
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
