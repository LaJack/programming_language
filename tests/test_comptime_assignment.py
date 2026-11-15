"""Comptime follows the runtime assignment rules as it executes (D14, D2, D19)."""

import unittest

from jack.compile_time_pass import CompileTimeError, CompileTimePass
from jack.parser import parse


def run(source):
    lines = []
    CompileTimePass(print_handler=lines.append).apply(parse(source))
    return [line.rsplit(' = ', 1)[-1] for line in lines]


class ComptimeAssignmentTests(unittest.TestCase):
    def test_storage_starts_unassigned_instead_of_zero_filled(self):
        for source, message in (
            ('comptime { i32 x; print(x); }', '"x" because it is uninitialized'),
            ('comptime i32 g; comptime print(g);', '"g" because it is uninitialized'),
            ('comptime { u8[2] b; u8 x = b[0]; }', '"b" because it is uninitialized'),
            ('comptime { str s; print(s); }', '"s" because it is uninitialized'),
            ('union C { a; b; } comptime { C c; C d = c; }', '"c" because it is uninitialized'),
        ):
            with self.subTest(source=source):
                with self.assertRaisesRegex(CompileTimeError, message):
                    run(source)

    def test_structs_are_assigned_field_by_field_and_used_whole_only_when_complete(self):
        point = 'struct P { i32 a; i32 b; } '
        self.assertEqual(['1', '2'], run(point + 'comptime { P p; p.a = 1; p.b = 2; P q = p; print(q.a); print(q.b); }'))
        for body, message in (
            ('P p; p.a = 1; print(p.b);', '"p.b" because it is uninitialized'),
            ('P p; p.a = 1; P q = p;', '"p" because it is partially initialized'),
        ):
            with self.subTest(body=body):
                with self.assertRaisesRegex(CompileTimeError, message):
                    run(point + 'comptime { ' + body + ' }')

    def test_parts_of_unassigned_values_are_not_assignable(self):
        for source in (
            'comptime { u8[2] b; b[0] = 1; }',
            'struct Q { i32 v; } struct P { Q q; } comptime { P p; p.q.v = 1; }',
        ):
            with self.subTest(source=source):
                with self.assertRaisesRegex(CompileTimeError, 'initialize it as a whole'):
                    run(source)
        self.assertEqual(['2'], run('comptime { u8[2] b; b = [1, 2]; print(b[1]); }'))

    def test_out_parameters_assign_unassigned_places_and_must_be_assigned(self):
        self.assertEqual(['4'], run('void set(&out i32 v) { v = 4; } comptime { i32 x; set(x); print(x); }'))
        self.assertEqual(['1'], run(
            'struct Q { i32 v; init(&out self) { self.v = 1; } } '
            'struct P { Q q; init(&out self) { self.q.init(); } } comptime { P p(); print(p.q.v); }'))
        with self.assertRaisesRegex(CompileTimeError, '"v" must be initialized before returning'):
            # A generic function used only at comptime is not checked statically
            # by stage 0, so comptime reports the missing assignment as it runs.
            run('void set(comptime i32 n, &out i32 v) { } comptime { i32 x; set(1, x); }')

    def test_writes_through_read_only_borrows_are_rejected(self):
        with self.assertRaisesRegex(CompileTimeError, 'read-only comptime borrow'):
            run('i32 f(comptime i32 n) { i32 y = 1; &in i32 r = &in y; r = 2; return y; } '
                'comptime i32 v = f(1);')
        with self.assertRaisesRegex(CompileTimeError, 'read-only comptime borrow'):
            run('struct C(comptime i32 N) { i32 v; void bad(&in self) { self.v = N; } } '
                'comptime { C(1) c = C(1) { v = 0 }; c.bad(); }')
        self.assertEqual(['3'], run(
            'struct C { i32 v; void set(&inout self) { self.v = 3; } } '
            'comptime { C c = C { v = 0 }; c.set(); print(c.v); }'))

    def test_constructed_declarations_run_init(self):
        self.assertEqual(['5'], run(
            'struct P { i32 a; init(&out self, i32 a) { self.a = a; } } comptime { P p(5); print(p.a); }'))


if __name__ == '__main__':
    unittest.main()
