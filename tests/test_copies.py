"""Values copy as bytes (D15): there are no moves and no copy constructors."""

import unittest

from jack.parser import ParseError, parse
from tests.test_array_literals import outputs as labelled_outputs


def outputs(test, source):
    """Printed values on the interpreter and natively, without their labels."""
    return [line.split(' = ')[-1] for line in labelled_outputs(test, source)]


class CopyTests(unittest.TestCase):
    maxDiff = None

    def test_parameters_assignments_and_returns_copy_values(self):
        self.assertEqual(["1", "2", "1", "9"], outputs(self, '''
            struct Pair { i32 left; i32[2] items; }
            void change(Pair pair) { pair.left = 5; pair.items[0] = 6; }
            Pair make() { Pair local = Pair { left = 9, items = [0, 0] }; return local; }
            i32 main(&in str[] arguments) {
                Pair first = Pair { left = 1, items = [1, 2] };
                change(first);
                Pair second = first;
                second.left = 2;
                print(first.left);
                print(second.left);
                print(first.items[0]);
                print(make().left);
                return 0;
            }
        '''))

    def test_copying_a_value_copies_its_pointers_not_their_pointees(self):
        # Two copies of a handle refer to the same storage, as in C.
        self.assertEqual(["7"], outputs(self, '''
            struct Handle { *inout i32 target; }
            i32 main(&in str[] arguments) {
                i32 value = 1;
                Handle first = Handle { target = raw(&inout value) };
                Handle second = first;
                unsafe { *second.target = 7; }
                print(value);
                return 0;
            }
        '''))

    def test_by_value_matches_bind_copies_of_payloads(self):
        self.assertEqual(["3", "3"], outputs(self, '''
            struct Box { i32 value; }
            union Slot { empty; full(Box box); }
            i32 main(&in str[] arguments) {
                Slot slot = Slot.full(Box { value = 3 });
                match (slot) {
                    .full(box) { box.value = 4; print(match (slot) { .full(b) => b.value, .empty => 0, }); }
                    .empty { }
                }
                Box kept = Box { value = 3 };
                Slot copy = Slot.full(kept);
                kept.value = 8;
                match (&in copy) { .full(box) { print(box.value); } .empty { } }
                return 0;
            }
        '''))

    def test_types_with_deinit_copy_and_release_only_explicitly(self):
        self.assertEqual(["1", "2"], outputs(self, '''
            struct Resource {
                i32 id;
                void deinit(&inout self) { print(self.id); }
            }
            Resource make(i32 id) { return Resource { id = id }; }
            void inspect(Resource resource) { }
            i32 main(&in str[] arguments) {
                Resource resource = make(1);
                inspect(resource);
                resource.deinit();
                resource = make(2);
                defer resource.deinit();
                return 0;
            }
        '''))

    def test_move_is_not_part_of_the_language(self):
        for source in (
            'void f(i32 a) { i32 b = move a; }',
            'void f(move i32 a) { }',
        ):
            with self.subTest(source=source):
                with self.assertRaises(ParseError):
                    parse(source)


if __name__ == '__main__':
    unittest.main()
