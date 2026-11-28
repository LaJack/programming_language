import subprocess
import tempfile
import unittest
from pathlib import Path

from jack.cleanup_lowering_pass import lower_hir_static_cleanups
from jack.comptime_externs import default_comptime_externs
from jack.hir_lowering_pass import compile_to_hir
from jack.llvm_emit_pass import emit_hir_llvm
from jack.parser import parse


class LLVMEmitPassTests(unittest.TestCase):
    def emit(
        self,
        source: str,
        *,
        source_path: Path | None = None,
        debug: bool = False,
        optimization: int = 0,
    ) -> str:
        program = lower_hir_static_cleanups(
            compile_to_hir(
                parse(source, source_path=source_path),
                print_handler=None,
                externs=default_comptime_externs(),
            )
        )
        return emit_hir_llvm(
            program, debug=debug, optimization=optimization
        )

    def compile_and_run(
        self, source: str, *, optimization: int = 0
    ) -> subprocess.CompletedProcess[str]:
        llvm_source = self.emit(source, optimization=optimization)
        with tempfile.TemporaryDirectory() as tmpdir:
            root = Path(tmpdir)
            module = root / 'main.ll'
            executable = root / 'program'
            module.write_text(llvm_source)
            compiled = subprocess.run(
                [
                    'clang',
                    str(module),
                    str(Path(__file__).parents[1] / 'jack/c_runtime/jack_std_io.c'),
                    '-I',
                    str(Path(__file__).parents[1] / 'jack/c_runtime'),
                    '-o',
                    str(executable),
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(0, compiled.returncode, compiled.stderr + '\n' + llvm_source)
            return subprocess.run(
                [str(executable)],
                cwd=Path(__file__).parents[1],
                capture_output=True,
                text=True,
                check=False,
            )

    def test_scalar_functions_compile_and_run(self):
        completed = self.compile_and_run('''
            i32 add(i32 left, i32 right) {
                return left + right;
            }

            i32 value = add(2, 3);
            print(value);
        ''')

        self.assertEqual(0, completed.returncode)
        self.assertEqual('value = 5\n', completed.stdout)

    def test_optimized_monomorphized_methods_are_forced_inline(self):
        source = '''
            struct Box(comptime type T) {
                T value;
                T get(&in self) { return self.value; }
            }
            Box(i32) box = Box(i32) { value = 0 };
            i32 value = box.get();
        '''

        unoptimized = self.emit(source, optimization=0)
        optimized = self.emit(source, optimization=2)

        self.assertNotIn('alwaysinline', unoptimized)
        self.assertIn('alwaysinline', optimized)

    def test_effect_aware_inlining_bypasses_raising_call_envelope(self):
        source = '''
            struct Failure { i32 code; }
            struct Box(comptime type T) {
                T value;
                T read(&in self, bool fail) raises Failure {
                    if (fail) { raise Failure { code = 7 }; }
                    return self.value;
                }
            }
            Box(i32) box = Box(i32) { value = 0 };
            try {
                i32 value = box.read(false);
                print(value);
            } catch Failure error {
                print(error.code);
            }
        '''

        llvm_source = self.emit(source, optimization=2)

        self.assertIn('inline.success.', llvm_source)
        self.assertNotIn('call.ok', llvm_source)
        self.assertNotRegex(
            llvm_source,
            r'call %jack\.result\.\d+ @"Box\$comptime\$T\$i32\.read"',
        )

    def test_effect_aware_inlining_preserves_returns_errors_and_order(self):
        completed = self.compile_and_run('''
            struct Failure { i32 code; }
            struct Choice(comptime type T) {
                T choose(&in self, T left, T right, bool fail) raises Failure {
                    print(left);
                    print(right);
                    if (fail) { raise Failure { code = 9 }; }
                    if (left > right) { return left; }
                    return right;
                }
            }
            Choice(i32) choice = Choice(i32) {  };
            try {
                i32 first = choice.choose(3, 4, false);
                print(first);
                i32 second = choice.choose(5, 6, true);
                print(second);
            } catch Failure error {
                print(error.code);
            }
        ''', optimization=2)

        self.assertEqual(0, completed.returncode)
        self.assertEqual(
            'left = 3\nright = 4\nfirst = 4\nleft = 5\nright = 6\nerror.code = 9\n',
            completed.stdout,
        )

    def test_effect_aware_inlining_is_disabled_for_debug_and_o0(self):
        source = '''
            struct Box(comptime type T) {
                T value;
                T get(&in self) { return self.value; }
            }
            Box(i32) box = Box(i32) { value = 0 };
            i32 value = box.get();
        '''

        unoptimized = self.emit(source, optimization=0)
        debug = self.emit(source, debug=True, optimization=2)

        self.assertNotIn('inline.success.', unoptimized)
        self.assertNotIn('inline.success.', debug)
        self.assertRegex(unoptimized, r'call i32 @"Box\$comptime\$T\$i32\.get"')
        self.assertRegex(debug, r'call i32 @"Box\$comptime\$T\$i32\.get"')

    def test_oversized_effect_aware_candidate_falls_back_to_call(self):
        statements = '\n'.join('value = value + 1;' for _ in range(410))
        source = f'''
            struct Box(comptime type T) {{
                T unused;
                i32 value;
                void work(&inout self) {{
                    i32 value = 0;
                    {statements}
                    self.value = value;
                }}
            }}
            Box(i32) box = Box(i32) {{ unused = 0, value = 0 }};
            box.work();
        '''

        llvm_source = self.emit(source, optimization=2)

        self.assertNotIn('inline.success.', llvm_source)
        self.assertRegex(
            llvm_source, r'call void @"Box\$comptime\$T\$i32\.work"'
        )

    def test_effect_aware_inlining_nests_and_recursion_falls_back(self):
        nested = self.emit('''
            struct Chain(comptime type T) {
                T value;
                T inner(&in self) { return self.value; }
                T outer(&in self) { return self.inner(); }
            }
            Chain(i32) chain = Chain(i32) { value = 0 };
            i32 value = chain.outer();
        ''', optimization=2)
        recursive = self.emit('''
            struct Counter(comptime type T) {
                T value;
                void descend(&in self, i32 count) {
                    if (count > 0) { self.descend(count - 1); }
                }
            }
            Counter(i32) counter = Counter(i32) { value = 0 };
            counter.descend(2);
        ''', optimization=2)

        self.assertGreaterEqual(nested.count('inline.success.'), 2)
        self.assertNotRegex(
            nested, r'call i32 @"Chain\$comptime\$T\$i32\.(?:inner|outer)"'
        )
        self.assertRegex(
            recursive,
            r'call void @"Counter\$comptime\$T\$i32\.descend"',
        )

    def test_struct_methods_constructors_and_cleanup_compile_and_run(self):
        completed = self.compile_and_run('''
            struct Counter {
                i32 value;

                init(&out self, i32 value) {
                    self.value = value;
                }

                void add(&inout self, i32 amount) {
                    self.value = self.value + amount;
                }

                void deinit(&inout self) {
                    print(self.value);
                }
            }

            void run() {
                Counter counter(3);
                defer counter.deinit();
                counter.add(4);
            }

            run();
        ''')

        self.assertEqual(0, completed.returncode)
        self.assertEqual('self.value = 7\n', completed.stdout)

    def test_arrays_slices_borrows_and_loops_compile_and_run(self):
        completed = self.compile_and_run('''
            void fill(&out i32[] values) {
                for (usize i = 0; i < len(values); i = i + usize(1)) {
                    values[i] = i32(i) + 1;
                }
            }

            i32[3] values = [0; 3];
            fill(values[..]);
            i32 total = values[0] + values[1] + values[2];
            print(total);
        ''')

        self.assertEqual(0, completed.returncode)
        self.assertEqual('total = 6\n', completed.stdout)

    def test_dynamic_slice_bounds_compile_and_run(self):
        completed = self.compile_and_run('''
            i32[5] values = [0; 5];
            i32 start = 1;
            i32 end = 4;
            &inout i32[] middle = &inout values[start..end];
            middle[0] = 12;
            print(middle[0]);
            print(len(middle));
        ''')

        self.assertEqual(0, completed.returncode)
        self.assertEqual('middle[0] = 12\nlen(middle) = 3\n', completed.stdout)

    def test_strings_formatting_and_conversions_compile_and_run(self):
        completed = self.compile_and_run('''
            str word = "jack";
            bool equal = word == "jack";
            u8 small = u8(7);
            i64 wide = i64(small);
            print(f"{word} {equal} {wide}");
        ''')

        self.assertEqual(0, completed.returncode)
        self.assertEqual('jack true 7\n', completed.stdout)

    def test_raising_functions_and_catches_compile_and_run(self):
        completed = self.compile_and_run('''
            struct AccessError {
                i32 code;
            }

            i32 fail() raises AccessError {
                raise AccessError { code = 42 };
            }

            try {
                i32 value = fail();
                print(value);
            } catch AccessError error {
                print(error.code);
            }
        ''')

        self.assertEqual(0, completed.returncode)
        self.assertEqual('error.code = 42\n', completed.stdout)

    def test_scalar_borrows_and_views_compile_and_run(self):
        completed = self.compile_and_run('''
            struct Packet {
                i32 header;
                i32 checksum;
            }

            view PacketView {
                in i32 header;
                out i32 checksum;
            }

            u8 max_value(&in u8 left, &in u8 right) {
                if (left > right) {
                    return left;
                }
                return right;
            }

            void update(&inout PacketView packet) {
                packet.checksum = packet.header + 1;
            }

            u8 left = 8;
            u8 right = 9;
            u8 biggest = max_value(left, right);
            Packet packet = Packet { header = 0, checksum = 0 };
            packet.header = 41;
            update(packet);
            print(biggest);
            print(packet.checksum);
        ''')

        self.assertEqual(0, completed.returncode)
        self.assertEqual('biggest = 9\npacket.checksum = 42\n', completed.stdout)

    def test_successful_raising_value_and_multiple_error_types(self):
        completed = self.compile_and_run('''
            struct FirstError { i32 code; }
            struct SecondError { i32 code; }

            i32 value(bool fail) raises FirstError, SecondError {
                if (fail) {
                    raise SecondError { code = 8 };
                }
                return 23;
            }

            try {
                i32 result = value(false);
                print(result);
                i32 ignored = value(true);
                print(ignored);
            } catch FirstError error {
                print(error.code);
            } catch SecondError error {
                print(error.code);
            }
        ''')

        self.assertEqual(0, completed.returncode)
        self.assertEqual('result = 23\nerror.code = 8\n', completed.stdout)

    def test_error_payloads_are_unions_without_allocation(self):
        llvm_source = self.emit('''
            struct ZebraError { i32 code; }
            struct AlphaError { i32 code; }

            void fail() raises ZebraError, AlphaError {
                raise ZebraError { code = 4 };
            }

            try {
                fail();
            } catch AlphaError error {
                print(error.code);
            } catch ZebraError error {
                print(error.code);
            }
        ''')

        # Both errors hold one i32, so the payload is a 4-byte union (D22, E1).
        self.assertIn('%jack.error.payload.4.4 = type { i32, [0 x i8] }', llvm_source)
        self.assertRegex(llvm_source, r'%jack\.result\.\d+ = type \{ i1, i32, %jack\.error\.payload\.4\.4 \}')
        self.assertNotIn('@malloc', llvm_source)

    def test_each_function_returns_a_payload_sized_to_its_own_errors(self):
        llvm_source = self.emit('''
            struct Small { u8 code; }
            struct Large { i64 first; i64 second; }
            i32 small() raises Small { raise Small { code = 1 }; }
            i32 large() raises Large, Small { raise Large { first = 1, second = 2 }; }
            i32 caller() raises Large, Small { return small() + large(); }
            try { print(caller()); } catch Small { print(1); } catch Large error { print(error.second); }
        ''')
        self.assertIn('%jack.error.payload.1.1 = type { i8, [0 x i8] }', llvm_source)
        self.assertIn('%jack.error.payload.16.8 = type { i64, [8 x i8] }', llvm_source)
        self.assertRegex(llvm_source, r'%jack\.result\.\d+ = type \{ i1, i32, %jack\.error\.payload\.1\.1, i32 \}')
        self.assertRegex(llvm_source, r'%jack\.result\.\d+ = type \{ i1, i32, %jack\.error\.payload\.16\.8, i32 \}')

    def test_all_allocas_are_emitted_in_function_entry_blocks(self):
        llvm_source = self.emit('''
            void repeat() {
                i32 index = 0;
                while (index < 3) {
                    i32 local = index;
                    print(local);
                    index = index + 1;
                }
            }
            repeat();
        ''')

        current_label = None
        for line in llvm_source.splitlines():
            stripped = line.strip()
            if stripped.endswith(':'):
                current_label = stripped[:-1]
            elif ' = alloca ' in stripped:
                self.assertEqual('entry', current_label, stripped)
        self.assertRegex(
            llvm_source,
            r'while\.body\.\d+:\n(?:  .*\n)*?  store i32 zeroinitializer, ptr %local',
        )

    def test_debug_ir_contains_deterministic_source_metadata(self):
        with tempfile.TemporaryDirectory() as tmpdir:
            source_path = Path(tmpdir) / 'program.jack'
            source = '''
                i32 add(i32 left, i32 right) {
                    return left + right;
                }
                i32 value = add(2, 3);
                print(value);
            '''
            source_path.write_text(source)
            release_ir = self.emit(source, source_path=source_path)
            debug_ir = self.emit(
                source, source_path=source_path, debug=True
            )
            repeated_ir = self.emit(
                source, source_path=source_path, debug=True
            )

        self.assertNotIn('!llvm.dbg.cu', release_ir)
        self.assertNotIn('!dbg', release_ir)
        self.assertEqual(debug_ir, repeated_ir)
        self.assertIn('!llvm.dbg.cu', debug_ir)
        self.assertIn('!DICompileUnit(language: DW_LANG_C11', debug_ir)
        self.assertIn('!DIFile(filename: "program.jack"', debug_ir)
        self.assertIn('!DISubprogram(name: "add"', debug_ir)
        self.assertIn('!DILocation(', debug_ir)
        self.assertIn('isOptimized: false', debug_ir)

    def test_optimized_debug_ir_is_accepted_by_clang(self):
        with tempfile.TemporaryDirectory() as tmpdir:
            root = Path(tmpdir)
            source_path = root / 'program.jack'
            source_path.write_text('i32 value = 7;\nprint(value);\n')
            llvm_source = self.emit(
                source_path.read_text(),
                source_path=source_path,
                debug=True,
                optimization=2,
            )
            module = root / 'main.ll'
            output = root / 'main.o'
            module.write_text(llvm_source)
            completed = subprocess.run(
                ['clang', '-x', 'ir', '-c', str(module), '-o', str(output)],
                capture_output=True,
                text=True,
                check=False,
            )

        self.assertEqual(0, completed.returncode, completed.stderr + llvm_source)
        self.assertIn('isOptimized: true', llvm_source)

    def test_debug_ir_describes_parameters_locals_and_aggregate_types(self):
        with tempfile.TemporaryDirectory() as tmpdir:
            source_path = Path(tmpdir) / 'locals.jack'
            source = '''
                struct Point {
                    i32 x;
                    init(&out self, i32 value) { self.x = value; }
                }

                i32 inspect(i32 input) {
                    Point point(input);
                    u8[2] bytes = [0; 2];
                    &inout u8[] slice = &inout bytes[..];
                    if (input == 1) {
                        i32 nested = point.x;
                        return nested;
                    }
                    return point.x;
                }

                i32 result = inspect(1);
                print(result);
            '''
            source_path.write_text(source)
            llvm_source = self.emit(
                source, source_path=source_path, debug=True
            )

        self.assertIn('declare void @llvm.dbg.declare', llvm_source)
        self.assertIn('!DILocalVariable(name: "input", arg: 1', llvm_source)
        self.assertIn('!DILocalVariable(name: "point"', llvm_source)
        self.assertIn('!DILocalVariable(name: "bytes"', llvm_source)
        self.assertIn('!DILocalVariable(name: "slice"', llvm_source)
        self.assertIn('!DILocalVariable(name: "nested"', llvm_source)
        self.assertIn('!DICompositeType(tag: DW_TAG_structure_type, name: "Point"', llvm_source)
        self.assertIn('!DICompositeType(tag: DW_TAG_array_type', llvm_source)
        self.assertIn('!DIDerivedType(tag: DW_TAG_pointer_type', llvm_source)
        self.assertIn('distinct !DILexicalBlock(', llvm_source)
        self.assertNotIn('jack_cleanup_return_value', llvm_source)

if __name__ == '__main__':
    unittest.main()
