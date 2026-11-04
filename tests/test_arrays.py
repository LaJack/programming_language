import io
import unittest

from jack.hir_lowering_pass import compile_to_hir
from contextlib import redirect_stdout

from jack.ast_nodes import BorrowExpression, FunctionCall, IndexExpression, SliceExpression, TypeReference
from jack.interpreter import Interpreter
from jack.parser import ParseError, parse
from jack.semantic_pass import SemanticError


class ArrayAndSliceTests(unittest.TestCase):
    def test_parser_reads_array_slice_and_borrow_syntax(self):
        ast = parse('''
            void fill(&inout u8[] dst) {
                dst[0] = 42;
            }

            u8[4] buffer = [0; 4];
            fill(buffer[..]);
        ''')

        function = ast[0]
        parameter_type = function.parameters[0].type
        self.assertEqual(TypeReference('u8', is_slice=True, borrow='inout'), parameter_type)
        self.assertEqual(IndexExpression, type(function.body[0].name))

        declaration = ast[1]
        self.assertEqual('u8', declaration.type.name)
        self.assertEqual(4, declaration.type.array_size.value)

        call = ast[2]
        self.assertEqual(FunctionCall, type(call))
        self.assertEqual(SliceExpression, type(call.parameters[0]))

    def test_parser_reads_in_out_and_inout_borrow_modes(self):
        ast = parse('''
            void use(&in u8[] src, &out u8[] dst, &inout u8[] scratch) {
            }
        ''')

        parameters = ast[0].parameters
        self.assertEqual(['in', 'out', 'inout'], [parameter.type.borrow for parameter in parameters])

    def test_parser_rejects_old_borrow_keywords(self):
        with self.assertRaisesRegex(ParseError, 'Expected in, out, or inout after &'):
            parse('void fill(&mut u8[] dst) {}')
        with self.assertRaisesRegex(ParseError, 'Expected in, out, or inout after &'):
            parse('void fill(&const u8[] dst) {}')

    def test_interpreter_out_slice_argument_writes_caller_array(self):
        source = '''
            void fill(&out u8[] dst) {
                dst[0] = 11;
            }

            u8[2] buffer = [0; 2];
            fill(buffer[..]);
            print(buffer[0]);
        '''

        output = io.StringIO()
        with redirect_stdout(output):
            Interpreter().eval_source_ast(parse(source))

        self.assertEqual('buffer[0] = 11\n', output.getvalue())

    def test_interpreter_rejects_read_through_out_slice(self):
        source = '''
            void fill(&out u8[] dst) {
                u8 value = dst[0];
            }
        '''

        with self.assertRaisesRegex(SemanticError, 'write-only borrow or slice'):
            Interpreter().eval_source_ast(parse(source))

    def test_interpreter_inout_slice_argument_mutates_caller_array(self):
        source = '''
            void fill(&inout u8[] dst) {
                dst[0] = 42;
            }

            u8[4] buffer = [0; 4];
            fill(buffer[..]);
            print(buffer[0]);
        '''

        output = io.StringIO()
        with redirect_stdout(output):
            Interpreter().eval_source_ast(parse(source))

        self.assertEqual('buffer[0] = 42\n', output.getvalue())

    def test_interpreter_exact_array_borrow_mutates_caller_array(self):
        source = '''
            void set_first(&inout u8[4] dst) {
                dst[0] = 7;
            }

            u8[4] buffer = [0; 4];
            set_first(buffer);
            print(buffer[0]);
        '''

        output = io.StringIO()
        with redirect_stdout(output):
            Interpreter().eval_source_ast(parse(source))

        self.assertEqual('buffer[0] = 7\n', output.getvalue())

    def test_interpreter_infers_borrow_for_borrow_parameters(self):
        source = '''
            void fill(&inout u8[] dst) {
                dst[0] = 42;
            }

            u8[4] buffer = [0; 4];
            fill(buffer[..]);
        '''

        output = io.StringIO()
        with redirect_stdout(output):
            Interpreter().eval_source_ast(parse(source))
        self.assertEqual('', output.getvalue())

    def test_interpreter_rejects_assignment_through_in_slice(self):
        source = '''
            void nope(&in u8[] src) {
                src[0] = 1;
            }

            u8[4] buffer = [0; 4];
            nope(buffer[..]);
        '''

        with self.assertRaisesRegex(SemanticError, 'read-only borrow or slice'):
            Interpreter().eval_source_ast(parse(source))

    def test_interpreter_reads_scalar_in_borrows_in_value_contexts(self):
        source = '''
            u8 pick(&in u8 a, &in u8 b) {
                if (a > b) {
                    return a;
                }
                return b;
            }

            u8 a = 8;
            u8 b = 9;
            u8 c = pick(a, b);
            print(c);
        '''

        output = io.StringIO()
        with redirect_stdout(output):
            Interpreter().eval_source_ast(parse(source))

        self.assertEqual('c = 9\n', output.getvalue())

    def test_c_emit_rejects_by_value_array_parameters(self):
        source = '''
            void take(u8[4] data) {
                print(data[0]);
            }
        '''

        with self.assertRaisesRegex(SemanticError, 'explicit borrow or slice'):
            compile_to_hir(parse(source))

    def test_parser_reads_borrowed_slice_variable_declaration(self):
        ast = parse('''
            u8[4] buffer = [0; 4];
            &inout u8[] window = &inout buffer[..];
        ''')

        declaration = ast[1]
        self.assertEqual(TypeReference('u8', is_slice=True, borrow='inout'), declaration.type)
        self.assertEqual(BorrowExpression, type(declaration.expr))
        self.assertEqual(SliceExpression, type(declaration.expr.expr))

    def test_interpreter_inout_slice_variable_mutates_caller_array(self):
        source = '''
            u8[4] buffer = [0; 4];
            &inout u8[] window = &inout buffer[1..3];
            window[0] = 9;
            print(window[0]);
            print(len(buffer));
            print(len(window));
        '''

        output = io.StringIO()
        with redirect_stdout(output):
            Interpreter().eval_source_ast(parse(source))

        self.assertEqual(
            'window[0] = 9\nlen(buffer) = 4\nlen(window) = 2\n',
            output.getvalue(),
        )

    def test_interpreter_rejects_assignment_through_in_slice_variable(self):
        source = '''
            u8[4] buffer = [0; 4];
            &in u8[] window = &in buffer[..];
            window[0] = 9;
        '''

        with self.assertRaisesRegex(SemanticError, 'read-only borrow or slice'):
            Interpreter().eval_source_ast(parse(source))

if __name__ == '__main__':
    unittest.main()
