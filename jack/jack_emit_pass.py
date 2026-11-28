from __future__ import annotations

try:
    from .ast_nodes import MemberExpression
    from .ast_nodes import (
        Assignment,
        BorrowExpression,
        CatchClause,
        CatchExpression,
        CompositeExpression,
        UnaryExpression,
        DereferenceExpression,
        EnumDeclaration,
        EnumVariantExpression,
        Expression,
        FormattedStringExpression,
        For,
        FunctionCall,
        FunctionDeclaration,
        If,
        ImplementationDeclaration,
        InterfaceDeclaration,
        IndexExpression,
        LiteralExpression,
        ModuleDeclaration,
        Match,
        ImportDeclaration,
        Print,
        Raise,
        Rethrow,
        Return,
        SliceExpression,
        ArrayLiteralExpression,
        ArrayRepeatExpression,
        StructLiteralExpression,
        Statement,
        Try,
        UnsafeBlock,
        Block,
        Defer,
        TypeDeclaration,
        TypeExpression,
        TypeReference,
        VariableDeclaration,
        VariableExpression,
        ViewDeclaration,
        ErrorSetDeclaration,
        FatalDeclaration,
        While,
    )
except ImportError:
    from ast_nodes import MemberExpression
    from ast_nodes import (
        Assignment,
        BorrowExpression,
        CatchClause,
        CatchExpression,
        CompositeExpression,
        UnaryExpression,
        DereferenceExpression,
        EnumDeclaration,
        EnumVariantExpression,
        Expression,
        FormattedStringExpression,
        For,
        FunctionCall,
        FunctionDeclaration,
        If,
        ImplementationDeclaration,
        InterfaceDeclaration,
        IndexExpression,
        LiteralExpression,
        ModuleDeclaration,
        Match,
        ImportDeclaration,
        Print,
        Raise,
        Rethrow,
        Return,
        SliceExpression,
        ArrayLiteralExpression,
        ArrayRepeatExpression,
        StructLiteralExpression,
        Statement,
        Try,
        UnsafeBlock,
        Block,
        Defer,
        TypeDeclaration,
        TypeExpression,
        TypeReference,
        VariableDeclaration,
        VariableExpression,
        ViewDeclaration,
        ErrorSetDeclaration,
        FatalDeclaration,
        While,
    )


class JackEmitError(Exception):
    pass


def emit_jack(ast: list[Statement]) -> str:
    return JackEmitPass().emit(ast)


class JackEmitPass:
    INDENT = '    '

    def emit(self, ast: list[Statement]) -> str:
        chunks = [self._statement(statement, 0) for statement in ast]
        chunks = [chunk for chunk in chunks if chunk]
        return '\n\n'.join(chunks) + ('\n' if chunks else '')

    def _statement(self, statement: Statement, level: int) -> str:
        if type(statement) is ModuleDeclaration:
            return self._line(level, f'module {statement.name};')
        if type(statement) is ImportDeclaration:
            return self._line(level, self._import_declaration(statement))
        if type(statement) is TypeDeclaration:
            return self._type_declaration(statement, level)
        if type(statement) is EnumDeclaration:
            return self._enum_declaration(statement, level)
        if type(statement) is InterfaceDeclaration:
            return self._interface_declaration(statement, level)
        if type(statement) is ImplementationDeclaration:
            return self._implementation_declaration(statement, level)
        if type(statement) is ViewDeclaration:
            return self._view_declaration(statement, level)
        if type(statement) is FatalDeclaration:
            members = ', '.join(self._type_reference(member) for member in statement.members)
            return self._line(level, f'fatal {members};')
        if type(statement) is ErrorSetDeclaration:
            prefix = self._declaration_prefix(statement, allow_extern=False)
            members = ', '.join(self._type_reference(member) for member in statement.members)
            return self._line(level, f'{prefix}errors {statement.name} {{ {members} }}')
        if type(statement) is FunctionDeclaration:
            return self._function_declaration(statement, level, method=False)
        if type(statement) is VariableDeclaration:
            return self._line(level, self._variable_declaration(statement) + ';')
        if type(statement) is Assignment:
            return self._line(level, f'{self._assignment_target(statement.name)} = {self._expression(statement.expr)};')
        if type(statement) is FunctionCall:
            return self._line(level, f'{self._function_call(statement)};')
        if type(statement) is CatchExpression:
            return self._line(level, f'{self._catch_expression(statement)};')
        if type(statement) is Return:
            if statement.expr is None:
                return self._line(level, 'return;')
            return self._line(level, f'return {self._expression(statement.expr)};')
        if type(statement) is Raise:
            return self._line(level, f'raise {self._expression(statement.expr)};')
        if type(statement) is Rethrow:
            return self._line(level, 'rethrow;')
        if type(statement) is Print:
            if statement.expr is not None:
                return self._line(level, f'print({self._expression(statement.expr)});')
            return self._line(level, f'print({statement.name});')
        if type(statement) is If:
            return self._if_statement(statement, level)
        if type(statement) is Match:
            return self._match_statement(statement, level)
        if type(statement) is While:
            return self._while_statement(statement, level)
        if type(statement) is For:
            return self._for_statement(statement, level)
        if type(statement) is Try:
            return self._try_statement(statement, level)
        if type(statement) is Defer:
            indent = self._line(level, '')
            inner = self._statement(statement.body[0], level)
            keyword = 'errdefer' if statement.on_error else 'defer'
            return f'{indent}{keyword} {inner[len(indent):]}'
        if type(statement) in {UnsafeBlock, Block}:
            prefix = 'unsafe ' if type(statement) is UnsafeBlock else ('comptime ' if statement.comptime else '')
            lines = [self._line(level, prefix + '{')]
            lines.extend(self._block_lines(statement.body, level + 1))
            lines.append(self._line(level, '}'))
            return '\n'.join(lines)
        raise JackEmitError(f'Unknown statement type "{type(statement).__name__}".')

    def _import_declaration(self, statement: ImportDeclaration) -> str:
        target = statement.module_name
        if statement.symbols is not None:
            target += '.{' + ', '.join(statement.symbols) + '}'
        if statement.alias is not None:
            target += f' as {statement.alias}'
        return f'import {target};'
    def _type_declaration(self, declaration: TypeDeclaration, level: int) -> str:
        prefix = self._declaration_prefix(declaration)
        if declaration.extern:
            return self._line(level, f'{prefix}type {declaration.name};')

        parameters = ''
        if declaration.parameters:
            parameters = '(' + ', '.join(self._parameter(parameter) for parameter in declaration.parameters) + ')'
        lines = [self._line(level, f'{prefix}struct {declaration.name}{parameters} {{')]

        for field in declaration.fields:
            lines.append(self._line(level + 1, self._field_declaration(field) + ';'))

        if declaration.fields and declaration.methods:
            lines.append('')

        for index, method in enumerate(declaration.methods):
            if index > 0:
                lines.append('')
            lines.append(self._function_declaration(method, level + 1, method=True))

        lines.append(self._line(level, '}'))
        return '\n'.join(lines)

    def _interface_declaration(self, declaration: InterfaceDeclaration, level: int) -> str:
        prefix = self._declaration_prefix(declaration, allow_extern=False)
        lines = [self._line(level, f'{prefix}interface {declaration.name} {{')]
        for method in declaration.methods:
            lines.append(self._function_signature(method, level + 1, method=True) + ';')
        lines.append(self._line(level, '}'))
        return '\n'.join(lines)

    def _enum_declaration(self, declaration: EnumDeclaration, level: int) -> str:
        parameters = ''
        if declaration.parameters:
            parameters = '(' + ', '.join(self._parameter(p) for p in declaration.parameters) + ')'
        lines = [self._line(level, f'{self._declaration_prefix(declaration)}union {declaration.name}{parameters} {{')]
        for variant in declaration.variants:
            payload = ''
            if variant.parameters:
                payload = '(' + ', '.join(self._parameter(p) for p in variant.parameters) + ')'
            lines.append(self._line(level + 1, f'{variant.name}{payload};'))
        for method in declaration.methods:
            lines.append('')
            lines.append(self._function_declaration(method, level + 1, method=True))
        lines.append(self._line(level, '}'))
        return '\n'.join(lines)

    def _implementation_declaration(
        self, declaration: ImplementationDeclaration, level: int
    ) -> str:
        parameters = ''
        if declaration.parameters:
            parameters = '(' + ', '.join(
                self._parameter(parameter) for parameter in declaration.parameters
            ) + ')'
        lines = [self._line(
            level,
            f'{declaration.type_name}{parameters} implements '
            f'{self._type_reference(declaration.interface)} {{',
        )]
        for use in declaration.uses:
            lines.append(self._line(level + 1, f'use {use.name};'))
        for method in declaration.methods:
            if len(lines) > 1:
                lines.append('')
            lines.append(self._function_declaration(method, level + 1, method=True))
        lines.append(self._line(level, '}'))
        return '\n'.join(lines)

    def _function_signature(
        self, declaration: FunctionDeclaration, level: int, method: bool
    ) -> str:
        parameters = ', '.join(
            self._parameter(parameter)
            for parameter in self._function_parameters(declaration, method)
        )
        if declaration.name in {'init', 'deinit'} and self._type_reference(declaration.return_type) == 'void':
            signature = f'{declaration.name}({parameters}){self._raises_clause(declaration)}'
        else:
            signature = (
                f'{self._type_reference(declaration.return_type)} {declaration.name}'
                f'({parameters}){self._raises_clause(declaration)}'
            )
        return self._line(level, signature)

    def _view_declaration(self, declaration: ViewDeclaration, level: int) -> str:
        prefix = self._declaration_prefix(declaration, allow_extern=False)
        lines = [self._line(level, f'{prefix}view {declaration.name} {{')]
        for field in declaration.fields:
            lines.append(
                self._line(
                    level + 1,
                    f'{field.mode} {self._type_reference(field.type)} {field.name};',
                )
            )
        lines.append(self._line(level, '}'))
        return '\n'.join(lines)

    def _function_declaration(
        self, declaration: FunctionDeclaration, level: int, method: bool
    ) -> str:
        prefix = self._declaration_prefix(declaration)
        parameters = ', '.join(
            self._parameter(parameter)
            for parameter in self._function_parameters(declaration, method)
        )
        header_name = declaration.name
        if method and declaration.name in {'init', 'deinit'} and self._type_reference(declaration.return_type) == 'void':
            header = f'{prefix}{header_name}({parameters}){self._raises_clause(declaration)}'
        else:
            header = f'{prefix}{self._type_reference(declaration.return_type)} {header_name}({parameters}){self._raises_clause(declaration)}'

        if declaration.extern:
            return self._line(level, header + ';')

        lines = [self._line(level, header + ' {')]
        lines.extend(self._block_lines(declaration.body, level + 1))
        lines.append(self._line(level, '}'))
        return '\n'.join(lines)

    def _variable_declaration(self, declaration: VariableDeclaration) -> str:
        prefix = self._declaration_prefix(declaration)
        if declaration.constant:
            prefix += 'const '
        source = f'{prefix}{self._type_reference(declaration.type)} {declaration.name}'
        if declaration.constructor_args is not None:
            args = ', '.join(self._expression(argument) for argument in declaration.constructor_args)
            return f'{source}({args})'
        if declaration.expr is not None:
            marker = 'comptime ' if declaration.comptime_initializer else ''
            return f'{source} = {marker}{self._expression(declaration.expr)}'
        return source

    def _field_declaration(self, declaration: VariableDeclaration) -> str:
        prefix = 'comptime ' if declaration.comptime else ''
        source = f'{prefix}{self._type_reference(declaration.type)} {declaration.name}'
        if declaration.expr is not None:
            source += f' = {self._expression(declaration.expr)}'
        return source

    def _parameter(self, declaration: VariableDeclaration) -> str:
        prefix = 'comptime ' if declaration.comptime else ''
        if (
            declaration.name == 'self'
            and declaration.type.name == 'self'
        ):
            return f'{prefix}&{declaration.type.borrow} self'
        result = f'{prefix}{self._type_reference(declaration.type)} {declaration.name}'
        if declaration.constraints:
            result += ': ' + ' + '.join(
                self._type_reference(constraint) for constraint in declaration.constraints
            )
        return result

    def _function_parameters(
        self, declaration: FunctionDeclaration, method: bool
    ) -> list[VariableDeclaration]:
        if method:
            if declaration.self_parameter is None:
                raise ValueError(f'Method "{declaration.name}" must declare an explicit self parameter.')
            return [declaration.self_parameter, *declaration.parameters]
        return declaration.parameters

    def _raises_clause(self, declaration: FunctionDeclaration) -> str:
        if declaration.raises_inferred:
            return ' raises'
        if not declaration.raises:
            return ''
        return ' raises ' + ', '.join(self._type_reference(error) for error in declaration.raises)

    def _if_statement(self, statement: If, level: int) -> str:
        lines: list[str] = []
        for index, branch in enumerate(statement.branches):
            keyword = 'if' if index == 0 else 'elif'
            lines.append(self._line(level, f'{keyword} ({self._expression(branch.condition)}) {{'))
            lines.extend(self._block_lines(branch.body, level + 1))
            lines.append(self._line(level, '}'))
        if statement.else_body is not None:
            lines[-1] += ' else {'
            lines.extend(self._block_lines(statement.else_body, level + 1))
            lines.append(self._line(level, '}'))
        return '\n'.join(lines)

    def _while_statement(self, statement: While, level: int) -> str:
        lines = [self._line(level, f'while ({self._expression(statement.condition)}) {{')]
        lines.extend(self._block_lines(statement.body, level + 1))
        lines.append(self._line(level, '}'))
        return '\n'.join(lines)

    def _match_statement(self, statement: Match, level: int) -> str:
        lines = [self._line(level, f'match ({self._expression(statement.scrutinee)}) {{')]
        for arm in statement.arms:
            pattern = self._match_pattern(arm)
            lines.append(self._line(level + 1, f'{pattern} {{'))
            lines.extend(self._block_lines(arm.body or [], level + 2))
            lines.append(self._line(level + 1, '}'))
        lines.append(self._line(level, '}'))
        return '\n'.join(lines)

    def _match_pattern(self, arm) -> str:
        if arm.variant_name is None:
            return '_'
        bindings = ''
        if arm.bindings:
            bindings = '(' + ', '.join(b.name or '_' for b in arm.bindings) + ')'
        return f'.{arm.variant_name}{bindings}'

    def _for_statement(self, statement: For, level: int) -> str:
        initializer = '' if statement.initializer is None else self._for_part(statement.initializer)
        condition = '' if statement.condition is None else self._expression(statement.condition)
        update = '' if statement.update is None else self._for_part(statement.update)
        lines = [self._line(level, f'for ({initializer}; {condition}; {update}) {{')]
        lines.extend(self._block_lines(statement.body, level + 1))
        lines.append(self._line(level, '}'))
        return '\n'.join(lines)

    def _try_statement(self, statement: Try, level: int) -> str:
        lines = [self._line(level, 'try {')]
        lines.extend(self._block_lines(statement.body, level + 1))
        lines.append(self._line(level, '}'))
        for catch in statement.catches:
            lines[-1] += f' catch {self._catch_name(catch)}{{'
            lines.extend(self._block_lines(catch.body, level + 1))
            lines.append(self._line(level, '}'))
        return '\n'.join(lines)

    def _for_part(self, statement: Statement) -> str:
        if type(statement) is VariableDeclaration:
            return self._variable_declaration(statement)
        if type(statement) is Assignment:
            return f'{self._assignment_target(statement.name)} = {self._expression(statement.expr)}'
        if type(statement) is FunctionCall:
            return self._function_call(statement)
        raise JackEmitError(f'Unsupported for clause statement "{type(statement).__name__}".')

    def _catch_name(self, catch: CatchClause) -> str:
        """The handler's head after `catch`, with its trailing space."""
        name = ', '.join(self._type_reference(error) for error in catch.error_types)
        if catch.name is not None:
            name += f' {catch.name}'
        return f'{name} ' if name else ''

    def _block_lines(self, statements: list[Statement], level: int) -> list[str]:
        return [self._statement(statement, level) for statement in statements]

    def _declaration_prefix(self, statement: Statement, allow_extern: bool = True) -> str:
        parts: list[str] = []
        if statement.public:
            parts.append('pub')
        if statement.comptime:
            parts.append('comptime')
        if getattr(statement, 'unsafe', False):
            parts.append('unsafe')
        if allow_extern and getattr(statement, 'extern', False):
            abi = getattr(statement, 'abi', None)
            if abi is None:
                parts.append('extern')
            else:
                parts.append(f'extern {self._string_literal(abi)}')
        return ''.join(part + ' ' for part in parts)

    def _type_reference(self, type_ref: TypeReference) -> str:
        prefix = ''
        if type_ref.borrow is not None:
            prefix = f'&{type_ref.borrow} '
        elif type_ref.pointer_mode is not None:
            nullable = '?' if type_ref.nullable else ''
            prefix = f'{nullable}*{type_ref.pointer_mode} '
        source = prefix + type_ref.name
        if type_ref.arguments:
            source += '(' + ', '.join(self._type_argument(argument) for argument in type_ref.arguments) + ')'
        if type_ref.is_slice:
            source += '[]'
        elif type_ref.array_size is not None:
            source += f'[{self._expression(type_ref.array_size)}]'
        return source

    def _type_argument(self, argument: object) -> str:
        if type(argument) is TypeReference:
            return self._type_reference(argument)
        if isinstance(argument, Expression):
            return self._expression(argument)
        return str(argument)

    def _assignment_target(self, target: str | Expression) -> str:
        if type(target) is str:
            return target
        return self._expression(target)

    def _expression(self, expression: Expression, parent_precedence: int = 0) -> str:
        precedence = self._precedence(expression)
        if type(expression) is LiteralExpression:
            source = self._literal(expression)
        elif type(expression) is VariableExpression:
            source = expression.name
        elif type(expression) is MemberExpression:
            source = f'{self._expression(expression.target, precedence)}.{expression.member}'
        elif type(expression) is FunctionCall:
            source = self._function_call(expression)
        elif type(expression) is CatchExpression:
            # Its fallback runs to the end, so nested it is parenthesized.
            source = f'({self._catch_expression(expression)})'
        elif type(expression) is CompositeExpression:
            source = (
                f'{self._expression(expression.left, precedence)} '
                f'{expression.operator} '
                f'{self._expression(expression.right, precedence + 1)}'
            )
        elif type(expression) is UnaryExpression:
            source = expression.operator + self._expression(expression.expr, precedence)
        elif type(expression) is FormattedStringExpression:
            source = self._formatted_string(expression)
        elif type(expression) is StructLiteralExpression:
            source = self._struct_literal(expression)
        elif type(expression) is ArrayLiteralExpression:
            source = '[' + ', '.join(self._expression(item) for item in expression.elements) + ']'
        elif type(expression) is ArrayRepeatExpression:
            source = f'[{self._expression(expression.value)}; {self._expression(expression.count)}]'
        elif type(expression) is EnumVariantExpression:
            source = f'{self._type_reference(expression.type_ref)}.{expression.variant_name}'
            if expression.arguments is not None:
                source += '(' + ', '.join(self._expression(a) for a in expression.arguments) + ')'
        elif type(expression) is Match:
            arms = ' '.join(
                f'{self._match_pattern(arm)} => {self._expression(arm.expr)},'
                for arm in expression.arms
            )
            source = f'match ({self._expression(expression.scrutinee)}) {{ {arms} }}'
        elif type(expression) is BorrowExpression:
            source = f'&{expression.mode} {self._expression(expression.expr, precedence)}'
        elif type(expression) is DereferenceExpression:
            source = f'*{self._expression(expression.expr, precedence)}'
        elif type(expression) is IndexExpression:
            source = f'{self._expression(expression.target, precedence)}[{self._expression(expression.index)}]'
        elif type(expression) is SliceExpression:
            source = self._slice_expression(expression, precedence)
        elif type(expression) is TypeExpression:
            source = self._type_reference(expression.type_ref)
        else:
            raise JackEmitError(f'Unknown expression type "{type(expression).__name__}".')

        if precedence < parent_precedence:
            return f'({source})'
        return source

    def _function_call(self, call: FunctionCall) -> str:
        return f'{self._expression(call.callee, self._precedence(call))}({", ".join(self._expression(argument) for argument in call.parameters)})'

    def _struct_literal(self, expression: StructLiteralExpression) -> str:
        fields = ', '.join(
            f'{field.name} = {self._expression(field.expr)}'
            for field in expression.fields
        )
        return f'{self._type_reference(expression.type_ref)} {{{fields}}}'

    def _slice_expression(self, expression: SliceExpression, precedence: int) -> str:
        start = '' if expression.start is None else self._expression(expression.start)
        end = '' if expression.end is None else self._expression(expression.end)
        return f'{self._expression(expression.target, precedence)}[{start}..{end}]'

    def _literal(self, literal: LiteralExpression) -> str:
        if literal.type == 'null':
            return 'null'
        if literal.type == 'bool' or type(literal.value) is bool:
            return 'true' if bool(literal.value) else 'false'
        if literal.type == 'str' or type(literal.value) is str:
            return self._string_literal(str(literal.value))
        if literal.type == 'type' and type(literal.value) is TypeReference:
            return self._type_reference(literal.value)
        if literal.value is None:
            return 'void()'
        return str(literal.value)

    def _formatted_string(self, expression: FormattedStringExpression) -> str:
        parts: list[str] = []
        for part in expression.parts:
            if type(part) is str:
                parts.append(self._formatted_text(part))
            elif isinstance(part, Expression):
                parts.append('{' + self._expression(part) + '}')
            else:
                parts.append(self._formatted_text(str(part)))
        return 'f"' + ''.join(parts) + '"'

    def _formatted_text(self, text: str) -> str:
        return self._escape_string_body(text).replace('{', '{{').replace('}', '}}')

    def _string_literal(self, value: str) -> str:
        return '"' + self._escape_string_body(value) + '"'

    def _escape_string_body(self, value: str) -> str:
        escaped: list[str] = []
        for char in value:
            if char == '\\':
                escaped.append('\\\\')
            elif char == '"':
                escaped.append('\\"')
            elif char == '\n':
                escaped.append('\\n')
            elif char == '\r':
                escaped.append('\\r')
            elif char == '\t':
                escaped.append('\\t')
            elif char == '\0':
                escaped.append('\\0')
            else:
                escaped.append(char)
        return ''.join(escaped)

    def _catch_expression(self, expression: CatchExpression) -> str:
        arms = []
        for arm in expression.arms:
            head = ', '.join(self._type_reference(error) for error in arm.error_types) or '_'
            if arm.name is not None:
                head += f' {arm.name}'
            if arm.value is not None:
                fallback = self._expression(arm.value)
            else:
                exit_statement = arm.body[-1]
                keyword = 'raise' if type(exit_statement) is Raise else 'return'
                fallback = keyword if exit_statement.expr is None else (
                    f'{keyword} {self._expression(exit_statement.expr)}'
                )
            arms.append(f'{head} => {fallback}')
        return f'{self._expression(expression.call, 11)} catch ' + ', '.join(arms)

    def _precedence(self, expression: Expression) -> int:
        if type(expression) is CompositeExpression:
            return {
                '||': 1, '&&': 2, '|': 3, '^': 4, '&': 5,
                '==': 6, '!=': 6, '<': 6, '<=': 6, '>': 6, '>=': 6,
                '<<': 7, '>>': 7, '+': 8, '-': 8,
                '*': 9, '/': 9, '%': 9,
            }.get(expression.operator, 1)
        if type(expression) in {
            BorrowExpression, DereferenceExpression, UnaryExpression
        }:
            return 10
        if type(expression) in {FunctionCall, MemberExpression, IndexExpression, SliceExpression}:
            return 11
        return 12

    def _line(self, level: int, source: str) -> str:
        return self.INDENT * level + source
