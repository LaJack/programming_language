"""Shared allocators: AllocatorRef, ArenaAllocator and CountingAllocator."""

from copy import deepcopy
from contextlib import redirect_stdout
import io
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

from jack.compile_time_pass import CompileTimeFeatureNotImplemented
from jack.compiler_driver import CompilationOptions, CompilerDriver
from jack.interpreter import Interpreter
from jack.runtime_externs import default_runtime_externs, malloc


ERRORS = 'CapacityError, LayoutError, AllocationError, BoundsError'

MAIN = '''
i32 main(&in str[] arguments) {
    try { run(); return 0; }
    catch CapacityError e { print("capacity"); }
    catch LayoutError e { print("layout"); }
    catch AllocationError e { print("allocation"); }
    catch BoundsError e { print("bounds"); }
    return 1;
}
'''

# Vectors of different element sizes and alignments grow inside one arena whose
# chunks are small, so allocations land at offsets that are aligned but not
# multiples of the element size, chunks fill and are replaced, and allocations
# larger than a chunk get dedicated chunks.
ARENA_PROGRAM = '''
import std.memory;
import std.collections.vector;

struct Wide { u64 a; u32 b; }

void run() raises ''' + ERRORS + ''' {
    ArenaAllocator arena(usize(96));
    defer arena.deinit();
    AllocatorRef(ArenaAllocator) bytes_memory(arena);
    AllocatorRef(ArenaAllocator) wide_memory(arena);
    AllocatorRef(ArenaAllocator) square_memory(arena);
    Vector(u8, AllocatorRef(ArenaAllocator)) bytes(bytes_memory, usize(1));
    Vector(Wide, AllocatorRef(ArenaAllocator)) wides(wide_memory, usize(1));
    Vector(u64, AllocatorRef(ArenaAllocator)) squares(square_memory, usize(0));
    usize i = usize(0);
    while (i < usize(100)) {
        bytes.push(u8(i));
        wides.push(Wide { a = u64(i) * u64(3), b = u32(i) });
        squares.push(u64(i) * u64(i));
        i = i + usize(1);
    }
    u64 sum = u64(0);
    i = usize(0);
    while (i < usize(100)) {
        sum = sum + u64(bytes.get(i)) + wides.get(i).a + u64(wides.get(i).b) + squares.get(i);
        i = i + usize(1);
    }
    print(sum);
    print(bytes.get(99));
    print(wides.get(57).a);
}
''' + MAIN

COUNTING_PROGRAM = '''
import std.memory;
import std.collections.vector;

void run() raises ''' + ERRORS + ''' {
    SystemAllocator system();
    CountingAllocator(SystemAllocator) counter(system);
    {
        AllocatorRef(CountingAllocator(SystemAllocator)) first_memory(counter);
        AllocatorRef(CountingAllocator(SystemAllocator)) second_memory(counter);
        Vector(i32, AllocatorRef(CountingAllocator(SystemAllocator))) first(first_memory, usize(0));
        defer first.deinit();
        Vector(u8, AllocatorRef(CountingAllocator(SystemAllocator))) second(second_memory, usize(4));
        defer second.deinit();
        first.push(1);
        first.push(2);
        first.push(3);
        second.push(u8(7));
        print(counter.live_allocations());
        print(first.get(2) + i32(second.get(0)));
    }
    print(counter.live_allocations());
    print(counter.total_allocations());
}
''' + MAIN


def run_program(test, source: str):
    """Run `source` on the interpreter and require the same output natively."""
    with tempfile.TemporaryDirectory() as directory:
        entry = Path(directory) / 'program.jack'
        entry.write_text(source)
        driver = CompilerDriver(print_handler=None)
        frontend = driver.compile_frontend(entry, CompilationOptions())
        output = io.StringIO()
        with redirect_stdout(output):
            status = Interpreter(externs=default_runtime_externs()).eval_hir_program(deepcopy(frontend.program), ['program'])
        test.assertEqual(0, status, output.getvalue())
        expected = output.getvalue()
        for optimization in (0, 2):
            with test.subTest(optimization=optimization):
                executable = Path(directory) / f'program-{optimization}'
                driver.emit_executable(
                    driver.lower_backend_program(deepcopy(frontend)), entry,
                    CompilationOptions(optimization=optimization, output=executable))
                result = subprocess.run([executable], capture_output=True, text=True, timeout=10)
                test.assertEqual((0, expected, ''), (result.returncode, result.stdout, result.stderr))
        return [line.split(' = ')[-1] for line in expected.splitlines()]


def address_sanitizer_available() -> bool:
    clang = shutil.which('clang')
    if clang is None:
        return False
    with tempfile.TemporaryDirectory() as directory:
        probe = Path(directory) / 'probe.c'
        probe.write_text('int main(void) { return 0; }\n')
        result = subprocess.run(
            [clang, '-fsanitize=address', str(probe), '-o', str(Path(directory) / 'probe')],
            capture_output=True)
        return result.returncode == 0


def sanitized_run(source: str) -> subprocess.CompletedProcess:
    """Build `source` with AddressSanitizer and leak detection, then run it."""
    with tempfile.TemporaryDirectory() as directory:
        entry = Path(directory) / 'program.jack'
        entry.write_text(source)
        temps = Path(directory) / 'temps'
        driver = CompilerDriver(print_handler=None)
        frontend = driver.compile_frontend(entry, CompilationOptions())
        driver.emit_executable(
            driver.lower_backend_program(frontend), entry,
            CompilationOptions(output=Path(directory) / 'program', save_temps=temps))
        sanitized = Path(directory) / 'sanitized'
        subprocess.run(
            ['clang', '-fsanitize=address,undefined', '-fno-sanitize-recover=all',
             '-Wno-override-module', str(temps / 'main.ll'), str(temps / 'jack_std_io.c'),
             '-lm', '-o', str(sanitized)],
            check=True, capture_output=True)
        return subprocess.run(
            [sanitized], capture_output=True, text=True, timeout=30,
            env={'ASAN_OPTIONS': 'detect_leaks=1'})


class AllocatorLibraryTests(unittest.TestCase):
    def test_arena_backs_containers_of_mixed_alignment(self):
        self.assertEqual(['353100', '99', '171'], run_program(self, ARENA_PROGRAM))

    def test_counting_allocator_counts_live_allocations_through_handles(self):
        # The first vector allocates its empty buffer, then capacities 1, 2 and
        # 4; the second allocates once. Every buffer is released.
        self.assertEqual(['2', '10', '0', '5'], run_program(self, COUNTING_PROGRAM))

    def test_arena_deinit_frees_every_chunk(self):
        # The interpreter tracks every malloc'd block, so this is exact: with
        # the explicit deinit nothing stays live, and without it chunks leak.
        def live_blocks(source):
            allocations = []

            def allocate(size):
                pointer = malloc(size)
                allocations.append(pointer)
                return pointer

            with tempfile.TemporaryDirectory() as directory:
                entry = Path(directory) / 'program.jack'
                entry.write_text(source)
                program = CompilerDriver(print_handler=None).compile_hir(entry)
                with redirect_stdout(io.StringIO()):
                    status = Interpreter(externs={**default_runtime_externs(), 'malloc': allocate}
                                         ).eval_hir_program(program, ['program'])
            self.assertEqual(0, status)
            self.assertGreater(len(allocations), 2)
            return sum(1 for pointer in allocations if pointer.allocation.live)

        self.assertEqual(0, live_blocks(ARENA_PROGRAM))
        self.assertGreater(live_blocks(ARENA_PROGRAM.replace('    defer arena.deinit();\n', '')), 0)

    def test_arena_frees_replaced_large_buffers_before_deinit(self):
        # Buffers too large for a chunk get chunks of their own, which growth
        # frees as soon as it replaces them; only the last one stays live.
        allocations = []

        def allocate(size):
            pointer = malloc(size)
            allocations.append(pointer)
            return pointer

        source = '''
import std.memory;
import std.collections.vector;
void run() raises ''' + ERRORS + ''' {
    ArenaAllocator arena(usize(64));
    AllocatorRef(ArenaAllocator) memory(arena);
    Vector(u64, AllocatorRef(ArenaAllocator)) values(memory, usize(0));
    usize i = usize(0);
    while (i < usize(1000)) { values.push(u64(i)); i = i + usize(1); }
    print(values.get(999));
}
''' + MAIN
        with tempfile.TemporaryDirectory() as directory:
            entry = Path(directory) / 'program.jack'
            entry.write_text(source)
            program = CompilerDriver(print_handler=None).compile_hir(entry)
            output = io.StringIO()
            with redirect_stdout(output):
                status = Interpreter(externs={**default_runtime_externs(), 'malloc': allocate}
                                     ).eval_hir_program(program, ['program'])
        self.assertEqual((0, 'values.get(999) = 999\n'), (status, output.getvalue()))
        live = [pointer for pointer in allocations if pointer.allocation.live]
        self.assertGreater(len(allocations), 8)
        # The arena is never deinitialized here. The 8- and 16-byte buffers
        # share the first 64-byte chunk, the 32-byte one needs a second, and
        # only the final dedicated buffer of the larger ones remains.
        self.assertEqual(3, len(live))

    @unittest.skipUnless(address_sanitizer_available(), 'clang with AddressSanitizer is required')
    def test_native_arena_has_no_invalid_accesses_or_detected_leaks(self):
        # LeakSanitizer scans stacks conservatively and can miss a leak, so
        # chunk release is proven above; this checks native memory safety.
        result = sanitized_run(ARENA_PROGRAM)
        self.assertEqual(0, result.returncode, result.stderr)
        self.assertEqual('', result.stderr)

    def test_comptime_raw_pointers_are_reported_as_unsupported(self):
        with tempfile.TemporaryDirectory() as directory:
            entry = Path(directory) / 'program.jack'
            entry.write_text('import std.memory;\ncomptime ArenaAllocator arena(usize(64));\n')
            with self.assertRaisesRegex(
                CompileTimeFeatureNotImplemented, 'raw pointer values are not implemented'
            ):
                CompilerDriver(print_handler=None).compile_frontend(entry, CompilationOptions())


class GenericVisibilityTests(unittest.TestCase):
    def test_library_generics_accept_a_type_private_to_the_caller(self):
        # A type argument is checked where it is spelled, not inside the
        # library generic it instantiates.
        self.assertEqual(['5'], run_program(self, '''
            import std.memory;
            import std.collections.vector;
            struct Local { i32 v; }
            void run() raises ''' + ERRORS + ''' {
                SystemAllocator system();
                Vector(Local, SystemAllocator) values(system, usize(0));
                values.push(Local { v = 5 });
                print(values.get(0).v);
            }
        ''' + MAIN))

    def test_a_private_type_argument_from_another_module_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / 'app').mkdir()
            (root / 'app' / 'defs.jack').write_text(
                'module app.defs;\npub struct Box(comptime type T) { T value; }\nstruct Secret { i32 v; }\n')
            entry = root / 'app' / 'main.jack'
            entry.write_text(
                'module app.main;\nimport app.defs as d;\n'
                'i32 main(&in str[] arguments) { d.Box(d.Secret) b; return 0; }\n')
            with self.assertRaisesRegex(Exception, 'Type "Secret" is private to module "app.defs"'):
                CompilerDriver(print_handler=None).compile_frontend(
                    entry, CompilationOptions(module_roots=(root,)))

    def test_interface_methods_dispatch_on_locals_of_a_constrained_type(self):
        self.assertEqual(['3'], run_program(self, '''
            interface Sized { usize size(&in self); }
            struct Three { usize size(&in self) { return 3; } }
            Three implements Sized { use size; }
            struct Holder(comptime type T: Sized) {
                T item;
                usize measure(&in self) {
                    &in T local = &in self.item;
                    return local.size();
                }
            }
            usize measure(comptime type T: Sized, &in T value) {
                &in T local = &in value;
                return local.size();
            }
            i32 main(&in str[] arguments) {
                Holder(Three) holder = Holder(Three) { item = Three { } };
                print(holder.measure() * measure(Three, holder.item) / usize(3));
                return 0;
            }
        '''))


if __name__ == '__main__':
    unittest.main()
