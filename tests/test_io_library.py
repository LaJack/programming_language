import io
import tempfile
import unittest

from jack.hir_lowering_pass import compile_to_hir
from contextlib import redirect_stdout
from pathlib import Path

from jack.cli import main
from jack.module_loader import load_source_file
from jack.semantic_pass import SemanticError
from tests.test_array_literals import outputs


def jack_string_literal(value: str) -> str:
    escaped = (
        value.replace('\\', '\\\\')
        .replace('"', '\\"')
        .replace('\n', '\\n')
        .replace('\r', '\\r')
        .replace('\t', '\\t')
        .replace('\0', '\\0')
    )
    return f'"{escaped}"'



def io_program(path: Path) -> str:
    return f"""
        import std.io;

        void run() raises IoError {{
            File file = open_read({jack_string_literal(str(path))});
            defer file.deinit();
            u8[4] buffer = [0; 4];
            usize bytes_read = file.read(buffer[..]);
            close(file);
            print(bytes_read);
            print(buffer[0]);
            print(buffer[1]);
            print(buffer[2]);
            print(buffer[3]);
        }}
        try {{ run(); }} catch IoError {{ print("io error"); }}
    """


def comptime_io_program(path: Path) -> str:
    return io_program(path)


class IoLibraryTests(unittest.TestCase):
    def test_cli_interpreter_reads_file_through_std_io(self):
        with tempfile.TemporaryDirectory() as tmpdir:
            root = Path(tmpdir)
            data = root / 'data.txt'
            data.write_bytes(b'Jack IO')
            source = root / 'main.jack'
            source.write_text(io_program(data))

            output = io.StringIO()
            with redirect_stdout(output):
                status = main(['-i', str(source)])

        self.assertEqual(0, status)
        self.assertEqual(
            'bytes_read = 4\n'
            'buffer[0] = 74\n'
            'buffer[1] = 97\n'
            'buffer[2] = 99\n'
            'buffer[3] = 107\n',
            output.getvalue(),
        )

    def test_cli_interpreter_runs_comptime_io_by_default(self):
        with tempfile.TemporaryDirectory() as tmpdir:
            root = Path(tmpdir)
            data = root / 'data.txt'
            data.write_bytes(b'Jack IO')
            source = root / 'main.jack'
            source.write_text(comptime_io_program(data))

            output = io.StringIO()
            with redirect_stdout(output):
                status = main(['-i', str(source)])

        self.assertEqual(0, status)
        self.assertEqual(
            'bytes_read = 4\n'
            'buffer[0] = 74\n'
            'buffer[1] = 97\n'
            'buffer[2] = 99\n'
            'buffer[3] = 107\n',
            output.getvalue(),
        )

    def test_cli_interpreter_accepts_legacy_comptime_io_flag(self):
        with tempfile.TemporaryDirectory() as tmpdir:
            root = Path(tmpdir)
            data = root / 'data.txt'
            data.write_bytes(b'Jack IO')
            source = root / 'main.jack'
            source.write_text(comptime_io_program(data))

            output = io.StringIO()
            with redirect_stdout(output):
                status = main(['--allow-comptime-io', '-i', str(source)])

        self.assertEqual(0, status)
        self.assertEqual(
            'bytes_read = 4\n'
            'buffer[0] = 74\n'
            'buffer[1] = 97\n'
            'buffer[2] = 99\n'
            'buffer[3] = 107\n',
            output.getvalue(),
        )

    def test_close_then_deferred_deinit_releases_the_file_once(self):
        # `close` borrows the file, so the caller's copy records that it is
        # closed and the deferred `deinit` does nothing; closing twice is a no-op.
        with tempfile.TemporaryDirectory() as tmpdir:
            data = Path(tmpdir) / 'data.txt'
            data.write_bytes(b'Jack IO')
            self.assertEqual(['count = 4'], outputs(self, f'''
                import std.io;
                void run(str path) raises IoError {{
                    File file = open_read(path);
                    defer file.deinit();
                    u8[4] buffer = [0; 4];
                    usize count = file.read(buffer[..]);
                    close(file);
                    close(file);
                    print(count);
                }}
                i32 main(&in str[] arguments) {{
                    try {{ run({jack_string_literal(str(data))}); }} catch IoError {{ return 1; }}
                    return 0;
                }}
            '''))

    def test_stdio_c_symbols_are_private_to_the_module(self):
        with tempfile.TemporaryDirectory() as tmpdir:
            root = Path(tmpdir)
            source = root / 'main.jack'
            source.write_text('''
                import std.io;

                &inout FILE raw_file;
            ''')

            with self.assertRaisesRegex(SemanticError, 'Type "FILE" is private'):
                compile_to_hir(load_source_file(source))

    def test_stdio_file_handle_field_is_private_to_the_module(self):
        with tempfile.TemporaryDirectory() as tmpdir:
            root = Path(tmpdir)
            source = root / 'main.jack'
            source.write_text('''
                import std.io;

                void inspect() raises IoError {
                    File file = open_read("");
                    print(file.handle);
                }
            ''')

            with self.assertRaisesRegex(SemanticError, 'Field "handle" is private'):
                compile_to_hir(load_source_file(source))

if __name__ == '__main__':
    unittest.main()
