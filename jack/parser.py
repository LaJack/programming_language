from dataclasses import dataclass
from pathlib import Path

try:
    from .ast_nodes import (
        Assignment,
        AstNode,
        MemberExpression,
        BorrowExpression,
        CatchArm,
        CatchClause,
        CatchExpression,
        CompositeExpression,
        UnaryExpression,
        EnumDeclaration,
        ErrorSetDeclaration,
        FatalDeclaration,
        EnumVariant,
        EnumVariantExpression,
        DereferenceExpression,
        Expression,
        FormattedStringExpression,
        For,
        ArrayLiteralExpression,
        ArrayRepeatExpression,
        StructLiteralExpression,
        StructLiteralField,
        FunctionCall,
        FunctionDeclaration,
        If,
        IfBranch,
        ImplementationDeclaration,
        InterfaceDeclaration,
        InterfaceUse,
        IndexExpression,
        LiteralExpression,
        ModuleDeclaration,
        Match,
        MatchArm,
        MatchBinding,
        ImportDeclaration,
        InvalidExpression,
        InvalidStatement,
        Print,
        Raise,
        Rethrow,
        Return,
        SliceExpression,
        SourceSpan,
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
        ViewField,
        While,
    )
except ImportError:
    from ast_nodes import (
        Assignment,
        AstNode,
        MemberExpression,
        BorrowExpression,
        CatchArm,
        CatchClause,
        CatchExpression,
        CompositeExpression,
        UnaryExpression,
        EnumDeclaration,
        ErrorSetDeclaration,
        FatalDeclaration,
        EnumVariant,
        EnumVariantExpression,
        DereferenceExpression,
        Expression,
        FormattedStringExpression,
        For,
        ArrayLiteralExpression,
        ArrayRepeatExpression,
        StructLiteralExpression,
        StructLiteralField,
        FunctionCall,
        FunctionDeclaration,
        If,
        IfBranch,
        ImplementationDeclaration,
        InterfaceDeclaration,
        InterfaceUse,
        IndexExpression,
        LiteralExpression,
        ModuleDeclaration,
        Match,
        MatchArm,
        MatchBinding,
        ImportDeclaration,
        InvalidExpression,
        InvalidStatement,
        Print,
        Raise,
        Rethrow,
        Return,
        SliceExpression,
        SourceSpan,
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
        ViewField,
        While,
    )


@dataclass(frozen=True)
class Token:
    kind: str
    value: object
    span: SourceSpan

    @property
    def line(self) -> int:
        return self.span.start_line

    @property
    def column(self) -> int:
        return self.span.start_column

    @property
    def end_line(self) -> int:
        return self.span.end_line

    @property
    def end_column(self) -> int:
        return self.span.end_column

    @property
    def offset(self) -> int:
        return self.span.start_offset

    @property
    def end_offset(self) -> int:
        return self.span.end_offset


class ParseError(Exception):
    def __init__(self, message: str, span: SourceSpan | None = None) -> None:
        super().__init__(message)
        self.message = message
        self.span = span


@dataclass(frozen=True)
class ParseDiagnostic:
    message: str
    span: SourceSpan | None


@dataclass(frozen=True)
class ParseResult:
    statements: list[Statement]
    diagnostics: list[ParseDiagnostic]


class Lexer:
    SYMBOLS = set('{}();,:+-.=<>![]&|^~*?/%')
    TWO_CHAR_SYMBOLS = {
        '==', '!=', '<=', '>=', '..', '=>', '&&', '||', '<<', '>>'
    }

    def __init__(self, source: str, source_path: str | Path | None = None) -> None:
        self.source = source
        self.source_path = (
            None if source_path is None else str(Path(source_path).resolve())
        )
        self.index = 0
        self.line = 1
        self.column = 1

    def tokenize(self) -> list[Token]:
        tokens: list[Token] = []

        while not self._is_at_end():
            char = self._peek()

            if char in ' \t\r':
                self._advance()
            elif char == '\n':
                self._advance_newline()
            elif char == '/' and self._peek_next() == '/':
                self._skip_line_comment()
            elif char == '/' and self._peek_next() == '*':
                self._skip_block_comment()
            elif char == 'f' and self._peek_next() == '"':
                tokens.append(self._formatted_string())
            elif char.isalpha() or char == '_':
                tokens.append(self._identifier())
            elif char.isdigit():
                tokens.append(self._number())
            elif char == '"':
                tokens.append(self._string())
            elif char + self._peek_next() in self.TWO_CHAR_SYMBOLS:
                tokens.append(self._fixed_token(char + self._peek_next()))
            elif char in self.SYMBOLS:
                tokens.append(self._fixed_token(char))
            else:
                raise ParseError(
                    f'Unexpected character {char!r} at {self.line}:{self.column}.',
                    self._span_from(
                        self.line,
                        self.column,
                        self.index,
                        self.line,
                        self.column + 1,
                        self.index + 1,
                    ),
                )

        tokens.append(self._make_token('EOF', '', self.line, self.column, self.index))
        return tokens

    def tokenize_recovering(
        self, diagnostics: list[ParseDiagnostic], max_diagnostics: int
    ) -> list[Token]:
        tokens: list[Token] = []
        while not self._is_at_end() and len(diagnostics) < max_diagnostics:
            start = self.index
            try:
                token = self._next_token()
                if token is not None:
                    tokens.append(token)
            except ParseError as err:
                diagnostics.append(ParseDiagnostic(err.message, err.span))
                ended_at_newline = self.source[self.index - 1:self.index] == '\n'
                if ended_at_newline and err.span is not None:
                    tokens.append(Token(';', ';', SourceSpan(
                        err.span.end_line,
                        err.span.end_column,
                        err.span.end_line,
                        err.span.end_column,
                        err.span.end_offset,
                        err.span.end_offset,
                        err.span.source_path,
                    )))
                if self.index == start:
                    if self._peek() == '\n':
                        self._advance_newline()
                    else:
                        self._advance()
                elif ended_at_newline:
                    self.line += 1
                    self.column = 1
        tokens.append(self._make_token('EOF', '', self.line, self.column, self.index))
        return tokens

    def _next_token(self) -> Token | None:
        char = self._peek()
        if char in ' \t\r':
            self._advance()
        elif char == '\n':
            self._advance_newline()
        elif char == '/' and self._peek_next() == '/':
            self._skip_line_comment()
        elif char == '/' and self._peek_next() == '*':
            self._skip_block_comment()
        elif char == 'f' and self._peek_next() == '"':
            return self._formatted_string()
        elif char.isalpha() or char == '_':
            return self._identifier()
        elif char.isdigit():
            return self._number()
        elif char == '"':
            return self._string()
        elif char + self._peek_next() in self.TWO_CHAR_SYMBOLS:
            return self._fixed_token(char + self._peek_next())
        elif char in self.SYMBOLS:
            return self._fixed_token(char)
        else:
            raise ParseError(
                f'Unexpected character {char!r} at {self.line}:{self.column}.',
                self._span_from(
                    self.line, self.column, self.index,
                    self.line, self.column + 1, self.index + 1,
                ),
            )
        return None

    def _identifier(self) -> Token:
        line = self.line
        column = self.column
        start = self.index
        while not self._is_at_end() and (self._peek().isalnum() or self._peek() == '_'):
            self._advance()
        return self._make_token('IDENT', self.source[start:self.index], line, column, start)

    def _number(self) -> Token:
        line = self.line
        column = self.column
        start = self.index
        while not self._is_at_end() and self._peek().isdigit():
            self._advance()
        if (
            not self._is_at_end()
            and self._peek() == '.'
            and self.index + 1 < len(self.source)
            and self.source[self.index + 1].isdigit()
        ):
            self._advance()
            while not self._is_at_end() and self._peek().isdigit():
                self._advance()
            return self._make_token('FLOAT', self.source[start:self.index], line, column, start)
        return self._make_token('INT', self.source[start:self.index], line, column, start)

    def _string(self) -> Token:
        line = self.line
        column = self.column
        start = self.index
        self._advance()

        chars: list[str] = []
        escapes = {
            '"': '"',
            '\\': '\\',
            'n': '\n',
            'r': '\r',
            't': '\t',
            '0': '\0',
        }

        while not self._is_at_end():
            char = self._advance()
            if char == '"':
                return self._make_token('STRING', ''.join(chars), line, column, start)
            if char == '\n':
                raise ParseError(f'Unterminated string literal at {line}:{column}.', self._span_from(line, column, start))
            if char == '\\':
                if self._is_at_end():
                    raise ParseError(f'Unterminated string literal at {line}:{column}.', self._span_from(line, column, start))
                escaped = self._advance()
                if escaped not in escapes:
                    raise ParseError(
                        f'Unknown escape sequence "\\{escaped}" at {self.line}:{self.column - 1}.',
                        self._span_from(
                            self.line,
                            self.column - 1,
                            self.index - 1,
                            self.line,
                            self.column,
                            self.index,
                        ),
                    )
                chars.append(escapes[escaped])
            else:
                chars.append(char)

        raise ParseError(f'Unterminated string literal at {line}:{column}.', self._span_from(line, column, start))

    def _formatted_string(self) -> Token:
        line = self.line
        column = self.column
        start = self.index
        self._advance()
        self._advance()

        chars: list[str] = []
        expression_depth = 0
        quoted_expression = False
        while not self._is_at_end():
            char = self._advance()
            if char == '"':
                if expression_depth == 0:
                    return self._make_token('FSTRING', ''.join(chars), line, column, start)
                quoted_expression = not quoted_expression
            if char == '\n':
                raise ParseError(f'Unterminated formatted string literal at {line}:{column}.', self._span_from(line, column, start))
            if char == '\\':
                if self._is_at_end():
                    raise ParseError(f'Unterminated formatted string literal at {line}:{column}.', self._span_from(line, column, start))
                chars.append(char)
                chars.append(self._advance())
            else:
                chars.append(char)
                if not quoted_expression:
                    if char == '{':
                        if expression_depth == 0 and not self._is_at_end() and self._peek() == '{':
                            chars.append(self._advance())
                        else:
                            expression_depth += 1
                    elif char == '}' and expression_depth:
                        expression_depth -= 1

        raise ParseError(f'Unterminated formatted string literal at {line}:{column}.', self._span_from(line, column, start))

    def _skip_line_comment(self) -> None:
        while not self._is_at_end() and self._peek() != '\n':
            self._advance()

    def _skip_block_comment(self) -> None:
        line = self.line
        column = self.column
        start = self.index
        self._advance()
        self._advance()

        while not self._is_at_end():
            if self._peek() == '*' and self._peek_next() == '/':
                self._advance()
                self._advance()
                return
            if self._peek() == '\n':
                self._advance_newline()
            else:
                self._advance()

        raise ParseError('Unterminated block comment.', self._span_from(line, column, start))

    def _fixed_token(self, value: str) -> Token:
        line = self.line
        column = self.column
        start = self.index
        for _ in value:
            self._advance()
        return self._make_token(value, value, line, column, start)

    def _make_token(
        self, kind: str, value: object, line: int, column: int, start: int
    ) -> Token:
        return Token(kind, value, self._span_from(line, column, start))

    def _span_from(
        self,
        start_line: int,
        start_column: int,
        start_offset: int,
        end_line: int | None = None,
        end_column: int | None = None,
        end_offset: int | None = None,
    ) -> SourceSpan:
        return SourceSpan(
            start_line,
            start_column,
            self.line if end_line is None else end_line,
            self.column if end_column is None else end_column,
            start_offset,
            self.index if end_offset is None else end_offset,
            self.source_path,
        )

    def _peek(self) -> str:
        return self.source[self.index]

    def _peek_next(self) -> str:
        if self.index + 1 >= len(self.source):
            return '\0'
        return self.source[self.index + 1]

    def _advance(self) -> str:
        char = self.source[self.index]
        self.index += 1
        self.column += 1
        return char

    def _advance_newline(self) -> None:
        self.index += 1
        self.line += 1
        self.column = 1

    def _is_at_end(self) -> bool:
        return self.index >= len(self.source)


class Parser:
    KEYWORDS = {
        'as',
        'bool',
        'catch',
        'comptime',
        'const',
        'defer',
        'elif',
        'else',
        'errdefer',
        'extern',
        'false',
        'for',
        'if',
        'import',
        'implements',
        'interface',
        'match',
        'module',
        'null',
        'in',
        'inout',
        'out',
        'print',
        'pub',
        'raise',
        'raises',
        'return',
        'rethrow',
        'struct',
        'true',
        'try',
        'unsafe',
        'union',
        'view',
        'while',
    }
    STATEMENT_KEYWORDS = {
        'defer', 'errdefer', 'for', 'if', 'match', 'print', 'raise', 'return', 'rethrow',
        'try', 'while',
    }

    def __init__(self, tokens: list[Token]) -> None:
        self.tokens = tokens
        self.current = 0
        # Where the innermost match-expression arm being parsed starts.
        self._match_arm_start: int | None = None

    def parse(self) -> list[Statement]:
        statements: list[Statement] = []

        while not self._check('EOF'):
            statements.append(self._declaration())

        return statements

    def _with_span(
        self, node: AstNode, start_token: Token, end_token: Token | None = None
    ) -> AstNode:
        node.span = self._span_from_tokens(start_token, end_token)
        return node

    def _span_from_tokens(
        self, start_token: Token, end_token: Token | None = None
    ) -> SourceSpan:
        if end_token is None:
            end_token = self._previous()
        return SourceSpan(
            start_token.span.start_line,
            start_token.span.start_column,
            end_token.span.end_line,
            end_token.span.end_column,
            start_token.span.start_offset,
            end_token.span.end_offset,
            start_token.span.source_path,
        )

    def _declaration(self) -> Statement:
        start_token = self._peek()
        return self._with_span(self._declaration_inner(), start_token)

    def _declaration_inner(self) -> Statement:
        if self._match_keyword('module'):
            return self._module_declaration()

        if self._match_keyword('import'):
            return self._import_declaration()

        if self._check('{') or self._check_statement_keyword():
            return self._statement()

        is_public = self._match_keyword('pub')
        is_const = self._match_keyword('const')
        is_comptime = self._match_keyword('comptime')
        is_unsafe = self._match_keyword('unsafe')
        is_extern = self._match_keyword('extern')
        if is_const and (is_comptime or is_unsafe or is_extern):
            raise self._error(
                self._previous(),
                'const declarations use a comptime initializer and cannot be comptime, unsafe, or extern.',
            )
        extern_abi = self._extern_abi() if is_extern else None

        if self._check('{') and not is_unsafe:
            if is_public or is_const or is_extern:
                raise self._error(self._peek(), 'Blocks cannot be public, const, or extern.')
            return Block(self._block(), comptime=is_comptime)

        if is_unsafe and self._check('{'):
            if is_public or is_comptime or is_extern:
                raise self._error(
                    self._peek(), 'unsafe blocks cannot have declaration modifiers.'
                )
            return UnsafeBlock(self._block())

        if self._looks_like_fatal():
            if is_public or is_const or is_comptime or is_unsafe or is_extern:
                raise self._error(self._peek(), 'A fatal declaration cannot have modifiers.')
            return self._fatal_declaration()

        if self._looks_like_error_set():
            if is_const or is_comptime or is_unsafe or is_extern:
                raise self._error(self._peek(), 'An error set can only be marked pub.')
            declaration = self._error_set_declaration()
            declaration.public = is_public
            return declaration

        if self._match_keyword('interface'):
            if is_const or is_comptime or is_unsafe or is_extern:
                raise self._error(self._previous(), 'interface cannot be comptime, unsafe, or extern.')
            declaration = self._interface_declaration()
            declaration.public = is_public
            return declaration

        if self._looks_like_implementation():
            if is_public or is_comptime or is_unsafe or is_extern:
                raise self._error(self._peek(), 'implementation declarations cannot have modifiers.')
            return self._implementation_declaration()

        if self._check_keyword('module') or self._check_keyword('import'):
            raise self._error(self._peek(), 'Module and import declarations cannot be modified.')

        if self._check_statement_keyword():
            if is_public:
                raise self._error(self._peek(), 'pub can only mark declarations.')
            if is_extern:
                raise self._error(self._peek(), 'extern can only mark type, variable, or function declarations.')
            if is_unsafe:
                raise self._error(self._peek(), 'unsafe can only mark function declarations or blocks.')
            statement = self._statement()
            statement.comptime = is_comptime
            return statement

        if is_extern and self._match_keyword('type'):
            if is_unsafe:
                raise self._error(self._previous(), 'unsafe cannot mark extern type declarations.')
            name = self._identifier_value('Expected extern type name.')
            self._consume(';', 'Expected ; after extern type declaration.')
            declaration = TypeDeclaration(name, [], extern=True, abi=extern_abi)
            declaration.comptime = is_comptime
            declaration.public = is_public
            return declaration
        if self._match_keyword('struct'):
            if is_const or is_extern or is_unsafe:
                raise self._error(self._previous(), 'struct cannot be unsafe or extern.')
            declaration = self._type_declaration()
            declaration.comptime = is_comptime
            declaration.public = is_public
            return declaration

        if self._match_keyword('union'):
            if is_const or is_extern or is_unsafe or is_comptime:
                raise self._error(self._previous(), 'union cannot be comptime, unsafe, or extern.')
            declaration = self._enum_declaration()
            declaration.public = is_public
            return declaration

        if self._match_keyword('view'):
            if is_extern:
                raise self._error(self._previous(), 'extern can only mark type, variable, or function declarations.')
            if is_comptime:
                raise self._error(self._previous(), 'comptime cannot mark view declarations.')
            if is_unsafe:
                raise self._error(self._previous(), 'unsafe cannot mark view declarations.')
            declaration = self._view_declaration()
            declaration.public = is_public
            return declaration

        start = self.current
        if self._can_start_type_reference():
            try:
                declared_type = self._speculative_type_reference()
            except ParseError:
                self.current = start
            else:
                # `f() catch ...` is a call, not a declaration of type `f()`.
                if self._check('IDENT') and not self._check_keyword('catch'):
                    name = self._identifier_value('Expected declaration name.')

                    if self._check('('):
                        if is_extern:
                            self._advance()
                            declaration = self._finish_extern_function_declaration(
                                name, declared_type, is_comptime, extern_abi, is_unsafe
                            )
                            declaration.public = is_public
                            return declaration

                        if self._matching_paren_is_followed_by_function_suffix():
                            if is_const:
                                raise self._error(
                                    self._previous(), 'const can only mark variable declarations.'
                                )
                            self._advance()
                            declaration = self._finish_function_declaration(
                                name, declared_type, is_comptime, is_unsafe
                            )
                            declaration.public = is_public
                            return declaration

                        self._advance()
                        if is_const:
                            raise self._error(
                                self._previous(), 'Const declarations cannot use constructor syntax.'
                            )
                        constructor_args = self._finish_argument_list('constructor')
                        self._consume(';', 'Expected ; after constructed variable declaration.')
                        return VariableDeclaration(
                            name,
                            declared_type,
                            constructor_args=constructor_args,
                            comptime=is_comptime,
                            public=is_public,
                        )

                    if is_extern:
                        if is_unsafe:
                            raise self._error(self._previous(), 'unsafe extern variables are not supported.')
                        self._consume(';', 'Expected ; after extern variable declaration.')
                        return VariableDeclaration(
                            name,
                            declared_type,
                            comptime=is_comptime,
                            public=is_public,
                            extern=True,
                            abi=extern_abi,
                        )

                    initializer = None
                    comptime_initializer = False
                    if self._match('='):
                        if is_const:
                            if not self._match_keyword('comptime'):
                                raise self._error(
                                    self._peek(), 'Expected comptime before a const initializer.'
                                )
                            comptime_initializer = True
                        if is_comptime and declared_type == TypeReference('type'):
                            initializer = self._type_binding_initializer()
                        else:
                            initializer = self._expression()
                    elif is_const:
                        raise self._error(
                            self._peek(), 'Const declarations require a comptime initializer.'
                        )
                    self._consume(';', 'Expected ; after variable declaration.')
                    return VariableDeclaration(
                        name,
                        declared_type,
                        initializer,
                        comptime=is_comptime,
                        public=is_public,
                        constant=is_const,
                        comptime_initializer=comptime_initializer,
                    )

        self.current = start
        if is_public:
            raise self._error(self._peek(), 'pub can only mark declarations.')
        if is_const:
            raise self._error(self._peek(), 'const can only mark top-level variable declarations.')
        if is_extern:
            raise self._error(self._peek(), 'extern can only mark type, variable, or function declarations.')
        if is_unsafe:
            raise self._error(self._peek(), 'unsafe can only mark function declarations or blocks.')
        statement = self._statement()
        statement.comptime = is_comptime
        return statement

    def _module_declaration(self) -> ModuleDeclaration:
        name = self._module_name('Expected module name.')
        self._consume(';', 'Expected ; after module declaration.')
        return ModuleDeclaration(name)

    def _import_declaration(self) -> ImportDeclaration:
        module_name, symbols = self._import_target()
        alias = None
        if self._match_keyword('as'):
            if symbols is not None:
                raise self._error(self._previous(), 'Selective imports cannot use an alias.')
            alias = self._identifier_value('Expected import alias.')
        self._consume(';', 'Expected ; after import declaration.')
        return ImportDeclaration(module_name, alias, symbols)

    def _import_target(self) -> tuple[str, list[str] | None]:
        parts = [self._identifier_value('Expected module name.')]
        symbols = None
        while self._match('.'):
            if self._match('{'):
                symbols = self._import_symbols()
                break
            parts.append(self._identifier_value('Expected module name after dot.'))
        return '.'.join(parts), symbols

    def _import_symbols(self) -> list[str]:
        symbols: list[str] = []
        if not self._check('}'):
            while True:
                symbols.append(self._identifier_value('Expected imported symbol name.'))
                if not self._match(','):
                    break
        self._consume('}', 'Expected } after imported symbols.')
        return symbols

    def _module_name(self, message: str) -> str:
        parts = [self._identifier_value(message)]
        while self._match('.'):
            parts.append(self._identifier_value('Expected module name after dot.'))
        return '.'.join(parts)
    def _type_declaration(self) -> TypeDeclaration:
        name = self._identifier_value('Expected struct name.')
        parameters: list[VariableDeclaration] = []
        if self._match('('):
            if not self._check(')'):
                while True:
                    parameters.append(self._parameter())
                    if not self._match(','):
                        break
            self._consume(')', 'Expected ) after struct parameters.')

        self._consume('{', 'Expected { before struct members.')

        fields: list[VariableDeclaration] = []
        methods: list[FunctionDeclaration] = []
        while not self._check('}'):
            if self._check('EOF'):
                raise self._error(self._peek(), 'Expected } after struct members.')
            member_start_token = self._peek()
            member_comptime = self._match_keyword('comptime')
            member_unsafe = self._match_keyword('unsafe')
            if self._check_special_method_name() and self._check_next('('):
                member_name = self._identifier_value('Expected method name.')
                self._consume('(', f'Expected ( after {member_name}.')
                method = self._with_span(
                    self._finish_function_declaration(
                        member_name, TypeReference('void'), member_comptime,
                        member_unsafe,
                    ),
                    member_start_token,
                )
                methods.append(self._method_declaration(name, method))
                continue

            member_type = self._type_reference()
            member_name = self._identifier_value('Expected member name.')

            if self._match('('):
                method = self._with_span(
                    self._finish_function_declaration(
                        member_name, member_type, member_comptime, member_unsafe
                    ),
                    member_start_token,
                )
                methods.append(self._method_declaration(name, method))
                continue

            self._consume(';', 'Expected ; after field declaration.')
            fields.append(
                self._with_span(
                    VariableDeclaration(member_name, member_type, comptime=member_comptime),
                    member_start_token,
                )
            )

        self._consume('}', 'Expected } after struct members.')
        self._match(';')
        return TypeDeclaration(name, fields, parameters, methods)

    def _enum_declaration(self) -> EnumDeclaration:
        name = self._identifier_value('Expected union name.')
        parameters: list[VariableDeclaration] = []
        if self._match('('):
            if not self._check(')'):
                while True:
                    parameters.append(self._parameter())
                    if not self._match(','):
                        break
            self._consume(')', 'Expected ) after union parameters.')
        self._consume('{', 'Expected { before union variants.')
        variants: list[EnumVariant] = []
        methods: list[FunctionDeclaration] = []
        while not self._check('}'):
            if self._check('EOF'):
                raise self._error(self._peek(), 'Expected } after union declaration.')
            start = self._peek()
            if self._check('IDENT') and (self._check_next(';') or self._check_next('(')):
                variant_name = self._identifier_value('Expected variant name.')
                payload: list[VariableDeclaration] = []
                if self._match('('):
                    if not self._check(')'):
                        while True:
                            payload.append(self._parameter())
                            if not self._match(','):
                                break
                    self._consume(')', 'Expected ) after variant payload.')
                self._consume(';', 'Expected ; after union variant.')
                variants.append(self._with_span(EnumVariant(variant_name, payload), start))
                continue
            return_type = self._type_reference()
            method_name = self._identifier_value('Expected union method name.')
            self._consume('(', f'Expected ( after {method_name}.')
            method = self._with_span(
                self._finish_function_declaration(method_name, return_type, False, False),
                start,
            )
            methods.append(self._method_declaration(name, method))
        self._consume('}', 'Expected } after union declaration.')
        self._match(';')
        return EnumDeclaration(name, variants, parameters, methods)

    def _interface_declaration(self) -> InterfaceDeclaration:
        name = self._identifier_value('Expected interface name.')
        self._consume('{', 'Expected { before interface methods.')
        methods: list[FunctionDeclaration] = []
        while not self._check('}'):
            if self._check('EOF'):
                raise self._error(self._peek(), 'Expected } after interface methods.')
            methods.append(self._interface_method())
        self._consume('}', 'Expected } after interface methods.')
        self._match(';')
        return InterfaceDeclaration(name, methods)

    def _interface_method(self) -> FunctionDeclaration:
        start = self._peek()
        is_comptime = self._match_keyword('comptime')
        is_unsafe = self._match_keyword('unsafe')
        if self._check_special_method_name() and self._check_next('('):
            name = self._identifier_value('Expected interface method name.')
            return_type = TypeReference('void')
        else:
            return_type = self._type_reference()
            name = self._identifier_value('Expected interface method name.')
        self._consume('(', f'Expected ( after {name}.')
        parameters = self._function_parameters()
        raises, raises_inferred = self._raises_clause()
        self._consume(';', 'Expected ; after interface method signature.')
        method = FunctionDeclaration(
            name, parameters, [], return_type, comptime=is_comptime,
            raises=raises, raises_inferred=raises_inferred,
            unsafe=is_unsafe,
        )
        return self._with_span(self._method_declaration('Self', method), start)

    def _looks_like_error_set(self) -> bool:
        """`errors Name {`: `errors` is a keyword only here, so it stays a name
        everywhere else."""
        return (
            self._check('IDENT') and self._peek().value == 'errors'
            and self.current + 2 < len(self.tokens)
            and self.tokens[self.current + 1].kind == 'IDENT'
            and self.tokens[self.current + 2].kind == '{'
        )

    def _looks_like_fatal(self) -> bool:
        """`fatal Name` followed by `,`, `;` or `.`: `fatal` is a keyword only in
        this module-level declaration, which no other declaration spells."""
        return (
            self._check('IDENT') and self._peek().value == 'fatal'
            and self.current + 2 < len(self.tokens)
            and self.tokens[self.current + 1].kind == 'IDENT'
            and self.tokens[self.current + 2].kind in {',', ';', '.'}
        )

    def _fatal_declaration(self) -> FatalDeclaration:
        self._advance()
        members = [self._type_reference()]
        while self._match(','):
            members.append(self._type_reference())
        self._consume(';', 'Expected ; after fatal errors.')
        return FatalDeclaration(members)

    def _error_set_declaration(self) -> ErrorSetDeclaration:
        self._advance()
        name = self._identifier_value('Expected error set name.')
        self._consume('{', 'Expected { after error set name.')
        if self._check('}'):
            raise self._error(self._peek(), 'An error set lists at least one error.')
        members = [self._type_reference()]
        while self._match(','):
            members.append(self._type_reference())
        self._consume('}', 'Expected } after error set members.')
        return ErrorSetDeclaration(name, members)

    def _looks_like_implementation(self) -> bool:
        if not self._check('IDENT'):
            return False
        index = self.current + 1
        if index < len(self.tokens) and self.tokens[index].kind == '(':
            depth = 0
            while index < len(self.tokens):
                kind = self.tokens[index].kind
                if kind == '(':
                    depth += 1
                elif kind == ')':
                    depth -= 1
                    if depth == 0:
                        index += 1
                        break
                index += 1
        return (
            index < len(self.tokens)
            and self.tokens[index].kind == 'IDENT'
            and self.tokens[index].value == 'implements'
        )

    def _implementation_declaration(self) -> ImplementationDeclaration:
        type_name = self._type_identifier_value('Expected implementing type name.')
        parameters: list[VariableDeclaration] = []
        if self._match('('):
            if not self._check(')'):
                while True:
                    parameters.append(self._parameter())
                    if not self._match(','):
                        break
            self._consume(')', 'Expected ) after implementation parameters.')
        if not self._match_keyword('implements'):
            raise self._error(self._peek(), 'Expected implements after type.')
        interface = self._type_reference()
        self._consume('{', 'Expected { before implementation entries.')
        methods: list[FunctionDeclaration] = []
        uses: list[InterfaceUse] = []
        while not self._check('}'):
            if self._check('EOF'):
                raise self._error(self._peek(), 'Expected } after implementation entries.')
            if self._match_keyword('use'):
                start = self._previous()
                name = self._identifier_value('Expected method name after use.')
                self._consume(';', 'Expected ; after use declaration.')
                uses.append(self._with_span(InterfaceUse(name), start))
                continue
            method_start = self._peek()
            is_comptime = self._match_keyword('comptime')
            is_unsafe = self._match_keyword('unsafe')
            if self._check_special_method_name() and self._check_next('('):
                name = self._identifier_value('Expected implementation method name.')
                return_type = TypeReference('void')
            else:
                return_type = self._type_reference()
                name = self._identifier_value('Expected implementation method name.')
            self._consume('(', f'Expected ( after {name}.')
            method = self._with_span(
                self._finish_function_declaration(
                    name, return_type, is_comptime, is_unsafe
                ),
                method_start,
            )
            methods.append(self._method_declaration('Self', method))
        self._consume('}', 'Expected } after implementation entries.')
        self._match(';')
        return ImplementationDeclaration(type_name, interface, parameters, methods, uses)

    def _method_declaration(self, type_name: str, method: FunctionDeclaration) -> FunctionDeclaration:
        if method.parameters and method.parameters[0].name == 'self':
            method.self_parameter = method.parameters[0]
            method.parameters = method.parameters[1:]
        return method

    def _view_declaration(self) -> ViewDeclaration:
        name = self._identifier_value('Expected view name.')
        self._consume('{', 'Expected { before view fields.')

        fields: list[ViewField] = []
        while not self._check('}'):
            if self._check('EOF'):
                raise self._error(self._peek(), 'Expected } after view fields.')
            field_start_token = self._peek()
            mode = self._borrow_mode('in view field declaration')
            field_type = self._type_reference()
            field_name = self._identifier_value('Expected view field name.')
            self._consume(';', 'Expected ; after view field declaration.')
            fields.append(
                self._with_span(
                    ViewField(field_name, field_type, mode),
                    field_start_token,
                )
            )

        self._consume('}', 'Expected } after view fields.')
        self._match(';')
        return ViewDeclaration(name, fields)

    def _finish_function_declaration(
        self, name: str, return_type: TypeReference, is_comptime: bool,
        is_unsafe: bool = False,
    ) -> FunctionDeclaration:
        parameters = self._function_parameters()
        raises, raises_inferred = self._raises_clause()
        body = self._block()
        return FunctionDeclaration(
            name,
            parameters,
            body,
            return_type=return_type,
            comptime=is_comptime,
            raises=raises,
            raises_inferred=raises_inferred,
            unsafe=is_unsafe,
        )

    def _finish_extern_function_declaration(
        self, name: str, return_type: TypeReference, is_comptime: bool,
        abi: str | None, is_unsafe: bool = False,
    ) -> FunctionDeclaration:
        parameters = self._function_parameters()
        raises, raises_inferred = self._raises_clause()
        self._consume(';', 'Expected ; after extern function declaration.')
        return FunctionDeclaration(
            name,
            parameters,
            [],
            return_type=return_type,
            comptime=is_comptime,
            extern=True,
            abi=abi,
            raises=raises,
            raises_inferred=raises_inferred,
            unsafe=is_unsafe,
        )

    def _extern_abi(self) -> str | None:
        if self._match('STRING'):
            return str(self._previous().value)
        return None

    def _raises_clause(self) -> tuple[list[TypeReference], bool]:
        if not self._match_keyword('raises'):
            return [], False
        if self._check('{') or self._check(';'):
            return [], True

        raises = [self._type_reference()]
        while self._match(','):
            raises.append(self._type_reference())
        return raises, False

    def _function_parameters(self) -> list[VariableDeclaration]:
        parameters: list[VariableDeclaration] = []
        if not self._check(')'):
            while True:
                parameters.append(self._parameter())
                if not self._match(','):
                    break
        self._consume(')', 'Expected ) after function parameters.')
        return parameters

    def _parameter(self) -> VariableDeclaration:
        start_token = self._peek()
        is_comptime = self._match_keyword('comptime')
        shorthand_start = self.current
        if self._match('&'):
            borrow_token = self._previous()
            borrow = self._borrow_mode('in self parameter')
            if self._check('IDENT') and self._peek().value == 'self' and (self._check_next(')') or self._check_next(',')):
                self_token = self._advance()
                parameter_type = self._with_span(
                    TypeReference('self', borrow=borrow),
                    borrow_token,
                    self_token,
                )
                return self._with_span(
                    VariableDeclaration(
                        'self', parameter_type, comptime=is_comptime,
                    ),
                    start_token,
                    self_token,
                )
            self.current = shorthand_start

        parameter_type = self._type_reference()
        parameter_name = self._identifier_value('Expected parameter name.')
        constraints: list[TypeReference] = []
        if self._match(':'):
            if not is_comptime or parameter_type.name != 'type':
                raise self._error(self._previous(), 'Only comptime type parameters may have constraints.')
            constraints.append(self._type_reference())
            while self._match('+'):
                constraints.append(self._type_reference())
        return self._with_span(
            VariableDeclaration(
                parameter_name, parameter_type, comptime=is_comptime,
                constraints=constraints,
            ),
            start_token,
        )

    def _type_reference(self) -> TypeReference:
        start_token = self._peek()
        return self._with_span(self._type_reference_inner(), start_token)

    def _speculative_type_reference(self) -> TypeReference:
        return self._type_reference()

    def _type_reference_inner(self) -> TypeReference:
        nullable = self._match('?')
        if nullable and not self._check('*'):
            raise self._error(
                self._peek(),
                'Nullable types are currently restricted to raw pointers.',
            )
        if self._match('*'):
            pointer_mode = None
            for mode in ('inout', 'in'):
                if self._match_keyword(mode):
                    pointer_mode = mode
                    break
            if pointer_mode is None:
                raise self._error(
                    self._peek(), 'Expected in or inout after * in raw pointer type.'
                )
            pointee = self._type_reference()
            if pointee.borrow is not None or pointee.pointer_mode is not None:
                raise self._error(
                    self._previous(), 'Raw pointer pointee must be an object type.'
                )
            return TypeReference(
                pointee.name,
                pointee.arguments,
                array_size=pointee.array_size,
                is_slice=pointee.is_slice,
                pointer_mode=pointer_mode,
                nullable=nullable,
            )
        borrow = None
        if self._match('&'):
            borrow = self._borrow_mode('in type reference')

        name = self._type_name_value('Expected type.')
        arguments: list[object] = []
        if self._match('('):
            if not self._check(')'):
                while True:
                    arguments.append(self._type_argument())
                    if not self._match(','):
                        break
            self._consume(')', 'Expected ) after type arguments.')

        array_size = None
        is_slice = False
        if self._match('['):
            if self._match(']'):
                is_slice = True
            else:
                array_size = self._expression()
                self._consume(']', 'Expected ] after array size.')

        return TypeReference(name, arguments, array_size=array_size, is_slice=is_slice, borrow=borrow)

    def _type_argument(self) -> object:
        if self._check('&') or self._check('*') or self._check('?'):
            return self._type_reference()
        if self._check_keyword('bool') and (
            self._check_next_type_suffix_or_arguments()
            or self._check_next(',')
            or self._check_next(')')
        ):
            return self._type_reference()
        if self._check('IDENT') and (self._check_next('.') or self._check_next_type_suffix_or_arguments()):
            return self._type_reference()
        return self._expression()

    def _check_next_type_suffix_or_arguments(self) -> bool:
        return self._check_next('(') or self._check_next('[')

    def _can_start_type_reference(self) -> bool:
        return (
            self._check('&') or self._check('*') or self._check('?')
            or self._check('IDENT')
        )

    def _block(self) -> list[Statement]:
        self._consume('{', 'Expected { before block.')

        statements: list[Statement] = []
        while not self._check('}'):
            if self._check('EOF'):
                raise self._error(self._peek(), 'Expected } after block.')
            statements.append(self._declaration())

        self._consume('}', 'Expected } after block.')
        return statements

    def _statement(self) -> Statement:
        start_token = self._peek()
        return self._with_span(self._statement_inner(), start_token)

    def _statement_inner(self) -> Statement:
        if self._check('{'):
            return Block(self._block())
        if self._match_keyword('unsafe'):
            return UnsafeBlock(self._block())

        if self._match_keyword('raise'):
            return self._raise_statement()

        if self._match_keyword('defer'):
            return Defer([self._statement()])

        if self._match_keyword('errdefer'):
            return Defer([self._statement()], on_error=True)

        if self._match_keyword('rethrow'):
            self._consume(';', 'Expected ; after rethrow statement.')
            return Rethrow()

        if self._match_keyword('return'):
            if self._match(';'):
                return Return()
            value = self._expression()
            self._consume(';', 'Expected ; after return value.')
            return Return(value)

        if self._match_keyword('match'):
            result = self._match_construct()
            if any(arm.expr is not None for arm in result.arms):
                raise self._error(self._previous(), 'Value-producing match cannot be used as a statement.')
            return result

        if self._match_keyword('print'):
            self._consume('(', 'Expected ( after print.')
            expr = self._expression()
            self._consume(')', 'Expected ) after print expression.')
            self._consume(';', 'Expected ; after print statement.')
            if type(expr) is FormattedStringExpression:
                return Print('', expr)
            if type(expr) is VariableExpression:
                return Print(expr.name)
            return Print(self._print_label(expr), expr)

        if self._match_keyword('if'):
            return self._if_statement()

        if self._match_keyword('while'):
            return self._while_statement()

        if self._match_keyword('for'):
            return self._for_statement()

        if self._match_keyword('try'):
            return self._try_statement()

        return self._simple_statement(consume_semicolon=True)

    def _raise_statement(self) -> Raise:
        expr = self._expression()
        self._consume(';', 'Expected ; after raise statement.')
        return Raise(expr)

    def _if_statement(self) -> If:
        branches = [IfBranch(self._parenthesized_expression('if'), self._block())]

        while self._match_keyword('elif'):
            branches.append(IfBranch(self._parenthesized_expression('elif'), self._block()))

        else_body = None
        if self._match_keyword('else'):
            else_body = self._block()

        return If(branches, else_body)

    def _while_statement(self) -> While:
        return While(self._parenthesized_expression('while'), self._block())

    def _for_statement(self) -> For:
        self._consume('(', 'Expected ( after for.')
        initializer = self._for_initializer()
        condition = None if self._check(';') else self._expression()
        self._consume(';', 'Expected ; after for condition.')
        update = None if self._check(')') else self._for_header_statement(allow_variable_declaration=False)
        self._consume(')', 'Expected ) after for clauses.')
        return For(initializer, condition, update, self._block())

    def _try_statement(self) -> Try:
        body = self._block()
        catches: list[CatchClause] = []
        while self._match_keyword('catch'):
            start_token = self._previous()
            error_types: list[TypeReference] = []
            binding_name = None
            if not self._check('{'):
                error_types.append(self._type_reference())
                while self._match(','):
                    error_types.append(self._type_reference())
                if not self._check('{'):
                    if len(error_types) > 1:
                        raise self._error(
                            self._peek(), 'Only a handler for a single error type can bind it.'
                        )
                    binding_name = self._identifier_value(
                        'Expected catch binding name or { after catch type.'
                    )
            catches.append(self._with_span(
                CatchClause(error_types, binding_name, self._block()), start_token
            ))

        if not catches:
            raise self._error(self._previous(), 'Expected catch after try block.')
        return Try(body, catches)

    def _parenthesized_expression(self, owner: str) -> Expression:
        self._consume('(', f'Expected ( after {owner}.')
        expr = self._expression()
        self._consume(')', f'Expected ) after {owner} condition.')
        return expr

    def _match_construct(self) -> Match:
        self._consume('(', 'Expected ( after match.')
        scrutinee = self._expression()
        self._consume(')', 'Expected ) after match value.')
        self._consume('{', 'Expected { before match arms.')
        arms: list[MatchArm] = []
        expression_form: bool | None = None
        while not self._check('}'):
            start = self._peek()
            variant_name = None
            bindings: list[MatchBinding] = []
            if self._check('IDENT') and self._peek().value == '_':
                self._advance()
            else:
                self._consume('.', 'Expected .variant or _ match pattern.')
                variant_name = self._identifier_value('Expected variant name.')
                if self._match('('):
                    if not self._check(')'):
                        while True:
                            token = self._consume('IDENT', 'Expected payload binding or _.')
                            bindings.append(MatchBinding(None if token.value == '_' else token.value))
                            if not self._match(','):
                                break
                    self._consume(')', 'Expected ) after match bindings.')
            if self._match('=>'):
                if expression_form is False:
                    raise self._error(self._previous(), 'Cannot mix match expression and statement arms.')
                expression_form = True
                enclosing_arm, self._match_arm_start = self._match_arm_start, self.current
                try:
                    arm = MatchArm(variant_name, bindings, expr=self._expression())
                finally:
                    self._match_arm_start = enclosing_arm
                self._consume(',', 'Expected , after match expression arm.')
            else:
                if expression_form is True:
                    raise self._error(self._peek(), 'Cannot mix match expression and statement arms.')
                expression_form = False
                arm = MatchArm(variant_name, bindings, body=self._block())
            arms.append(self._with_span(arm, start))
        self._consume('}', 'Expected } after match arms.')
        return Match(scrutinee, arms)

    def _for_initializer(self) -> Statement | None:
        if self._match(';'):
            return None
        initializer = self._for_header_statement(allow_variable_declaration=True)
        self._consume(';', 'Expected ; after for initializer.')
        return initializer

    def _for_header_statement(self, allow_variable_declaration: bool) -> Statement:
        start_token = self._peek()
        is_comptime = self._match_keyword('comptime')
        start = self.current

        if allow_variable_declaration and self._can_start_type_reference():
            try:
                declared_type = self._speculative_type_reference()
            except ParseError:
                self.current = start
            else:
                if self._check('IDENT') and not self._check_keyword('catch'):
                    name = self._identifier_value('Expected declaration name.')
                    if self._check('('):
                        self._advance()
                        constructor_args = self._finish_argument_list('constructor')
                        return self._with_span(
                            VariableDeclaration(
                                name, declared_type, constructor_args=constructor_args, comptime=is_comptime
                            ),
                            start_token,
                        )

                    initializer = None
                    if self._match('='):
                        initializer = self._expression()
                    return self._with_span(
                        VariableDeclaration(name, declared_type, initializer, comptime=is_comptime),
                        start_token,
                    )

        self.current = start
        statement = self._simple_statement(consume_semicolon=False)
        statement.comptime = is_comptime
        return statement

    def _simple_statement(self, consume_semicolon: bool) -> Statement:
        target = self._assignment_target()
        if isinstance(target, (FunctionCall, CatchExpression)):
            if consume_semicolon:
                self._consume(';', 'Expected ; after function call.')
            return target
        if self._match('='):
            value = self._expression()
            if consume_semicolon:
                self._consume(';', 'Expected ; after assignment.')
            return Assignment(target, value)

        raise self._error(self._previous(), 'Expected assignment or function call statement.')

    def _expression(self) -> Expression:
        start_token = self._peek()
        return self._with_span(self._logical_or(), start_token)

    def _logical_or(self) -> Expression:
        expr = self._logical_and()
        while self._match('||'):
            expr = CompositeExpression(expr, self._logical_and(), '||')
        return expr

    def _logical_and(self) -> Expression:
        expr = self._bitwise_or()
        while self._match('&&'):
            expr = CompositeExpression(expr, self._bitwise_or(), '&&')
        return expr

    def _bitwise_or(self) -> Expression:
        expr = self._bitwise_xor()
        while self._match('|'):
            expr = CompositeExpression(expr, self._bitwise_xor(), '|')
        return expr

    def _bitwise_xor(self) -> Expression:
        expr = self._bitwise_and()
        while self._match('^'):
            expr = CompositeExpression(expr, self._bitwise_and(), '^')
        return expr

    def _bitwise_and(self) -> Expression:
        expr = self._comparison()
        while self._match('&'):
            expr = CompositeExpression(expr, self._comparison(), '&')
        return expr

    def _comparison(self) -> Expression:
        expr = self._shift()

        while self._match('==', '!=', '<', '>', '<=', '>='):
            operator = self._previous().value
            right = self._shift()
            expr = CompositeExpression(expr, right, operator)

        return expr

    def _shift(self) -> Expression:
        expr = self._addition()
        while self._match('<<', '>>'):
            operator = self._previous().value
            expr = CompositeExpression(expr, self._addition(), operator)
        return expr

    def _addition(self) -> Expression:
        expr = self._multiplication()

        while self._match('+', '-'):
            operator = self._previous().value
            right = self._multiplication()
            expr = CompositeExpression(expr, right, operator)

        return expr

    def _multiplication(self) -> Expression:
        expr = self._borrow()
        while self._match('*', '/', '%'):
            operator = self._previous().value
            right = self._borrow()
            expr = CompositeExpression(expr, right, operator)
        return expr

    def _borrow(self) -> Expression:
        if self._match('~'):
            return UnaryExpression('~', self._borrow())
        if self._match('-'):
            start = self._previous()
            return self._with_span(self._negated(self._borrow()), start)
        if self._match('&'):
            mode = self._borrow_mode('')
            return BorrowExpression(mode, self._borrow())
        if self._match('*'):
            return DereferenceExpression(self._borrow())
        return self._postfix()

    def _negated(self, operand: Expression) -> Expression:
        # A negated number is a literal, so it takes its type from context and
        # is range-checked as a whole: `i8 x = -128` does not pass through 128.
        if (
            type(operand) is LiteralExpression
            and operand.type in {'i32', 'f64'}
            and operand.value >= 0
        ):
            return LiteralExpression(-operand.value, operand.type)
        return UnaryExpression('-', operand)

    def _borrow_mode(self, context: str) -> str:
        for mode in ('inout', 'in', 'out'):
            if self._match_keyword(mode):
                return mode
        suffix = f' {context}' if context else ''
        raise self._error(self._peek(), f'Expected in, out, or inout after &{suffix}.')

    def _postfix(self) -> Expression:
        start = self._peek()
        expr = self._postfix_from(self._with_span(self._primary(), start), start)
        if self._check_keyword('catch'):
            return self._catch_expression(expr, start)
        return expr

    def _catch_expression(self, call: Expression, start_token: Token) -> CatchExpression:
        """`call catch E => fallback, F => other` (D22). Only a call takes `catch`;
        a fallback is a full expression, and another arm follows a comma only if
        an error name or `_` and then `=>` come next."""
        if type(call) is not FunctionCall:
            raise self._error(self._peek(), 'Only a call can take catch.')
        self._advance()
        arms = [self._catch_arm()]
        while (
            self._check(',') and not self._comma_ends_match_arm()
            and self._looks_like_catch_arm(self.current + 1)
        ):
            self._advance()
            arms.append(self._catch_arm())
        return self._with_span(CatchExpression(call, arms), start_token)

    def _catch_arm(self) -> CatchArm:
        start = self._peek()
        error_types: list[TypeReference] = []
        name = None
        if self._check('IDENT') and self._peek().value == '_':
            self._advance()
        else:
            error_types.append(self._type_reference())
            while self._match(','):
                error_types.append(self._type_reference())
            if not self._check('=>'):
                if len(error_types) > 1:
                    raise self._error(self._peek(), 'Only a handler for a single error type can bind it.')
                name = self._identifier_value('Expected binding name or => after catch type.')
        self._consume('=>', 'Expected => after catch arm errors.')
        body: list[Statement] = []
        value = None
        exit_start = self._peek()
        if self._match_keyword('raise'):
            body.append(self._with_span(Raise(self._expression()), exit_start))
        elif self._match_keyword('return'):
            expr = None if self._check(',', ';', ')', ']', '}') else self._expression()
            body.append(self._with_span(Return(expr), exit_start))
        else:
            value = self._expression()
        return self._with_span(CatchArm(error_types, name, body, value=value), start)

    def _looks_like_catch_arm(self, index: int) -> bool:
        """Whether the tokens from `index` start a catch arm: `_ =>`, or error
        names separated by commas, an optional binding, then `=>`."""
        tokens = self.tokens
        def at(position: int, kind: str) -> bool:
            return position < len(tokens) and tokens[position].kind == kind
        if at(index, 'IDENT') and tokens[index].value == '_':
            return at(index + 1, '=>')
        position = index
        while True:
            if not at(position, 'IDENT'):
                return False
            position += 1
            while at(position, '.') and at(position + 1, 'IDENT'):
                position += 2
            if at(position, ','):
                position += 1
                continue
            if at(position, 'IDENT'):
                position += 1
            return at(position, '=>')

    def _comma_ends_match_arm(self) -> bool:
        """Inside a match-expression arm, a comma at the arm's own bracket depth
        ends the arm, so it is not a catch arm separator there."""
        if self._match_arm_start is None:
            return False
        depth = 0
        for token in self.tokens[self._match_arm_start:self.current]:
            if token.kind in {'(', '[', '{'}:
                depth += 1
            elif token.kind in {')', ']', '}'}:
                depth -= 1
        return depth == 0

    def _postfix_from(self, expr: Expression, start_token: Token) -> Expression:
        while True:
            if self._match('.'):
                token = self._peek()
                member = self._identifier_value('Expected member name after .')
                expr = self._with_span(MemberExpression(expr, member, member_span=token.span), start_token)
                continue
            if self._match('('):
                if isinstance(expr, MemberExpression) and expr.member == 'cast':
                    arguments = self._finish_type_query_argument_list('cast')
                else:
                    arguments = self._finish_argument_list('function')
                expr = self._with_span(FunctionCall(expr, arguments), start_token)
                continue
            if not self._match('['):
                break
            if self._match('..'):
                start = None
                end = None if self._check(']') else self._expression()
                self._consume(']', 'Expected ] after slice expression.')
                expr = self._with_span(SliceExpression(expr, start, end), start_token)
                continue

            first = self._expression()
            if self._match('..'):
                end = None if self._check(']') else self._expression()
                self._consume(']', 'Expected ] after slice expression.')
                expr = self._with_span(SliceExpression(expr, first, end), start_token)
            else:
                self._consume(']', 'Expected ] after index expression.')
                expr = self._with_span(IndexExpression(expr, first), start_token)

        return expr

    def _assignment_target(self) -> Expression:
        if self._match('*'):
            return DereferenceExpression(self._borrow())
        return self._postfix()

    def _primary(self) -> Expression:
        if self._match_keyword('match'):
            result = self._match_construct()
            if any(arm.body is not None for arm in result.arms):
                raise self._error(self._previous(), 'Statement match cannot be used as an expression.')
            return result

        if self._match_keyword('null'):
            return LiteralExpression(None, 'null')

        if self._match_keyword('true'):
            return LiteralExpression(True, 'bool')

        if self._match_keyword('false'):
            return LiteralExpression(False, 'bool')

        if self._match('INT'):
            return LiteralExpression(int(self._previous().value), 'i32')

        if self._match('FLOAT'):
            return LiteralExpression(float(self._previous().value), 'f64')

        if self._match('STRING'):
            return LiteralExpression(self._previous().value, 'str')

        if self._match('FSTRING'):
            token = self._previous()
            return self._formatted_string_expression(token.value, token)

        if self._match_keyword('bool'):
            if self._match('('):
                return self._finish_function_call('bool')
            raise self._error(self._previous(), 'Expected bool conversion call.')

        if self._match('('):
            expr = self._expression()
            self._consume(')', 'Expected ) after expression.')
            return expr

        if self._match('['):
            return self._array_literal_expression()

        if self._check('IDENT'):
            start = self.current
            try:
                type_ref = self._speculative_type_reference()
            except ParseError:
                self.current = start
            else:
                if self._match('{'):
                    return self._struct_literal_expression(type_ref)
                self.current = start

            name_start = self.current
            name = self._name()
            if self._match('('):
                tokens = self.tokens[name_start:self.current - 1]
                callee: Expression = VariableExpression(str(tokens[0].value), span=tokens[0].span)
                for token in tokens[2::2]:
                    callee = MemberExpression(callee, str(token.value), member_span=token.span)
                    callee.span = SourceSpan(
                        tokens[0].line, tokens[0].column, token.end_line, token.end_column,
                        tokens[0].span.start_offset, token.span.end_offset, token.span.source_path,
                    )
                call = self._finish_function_call(name)
                call.callee = callee
                return call
            return VariableExpression(name)

        raise self._error(self._peek(), 'Expected expression.')

    def _array_literal_expression(self) -> ArrayLiteralExpression | ArrayRepeatExpression:
        elements: list[Expression] = []
        if not self._check(']'):
            elements.append(self._expression())
            if self._match(';'):
                count = self._expression()
                self._consume(']', 'Expected ] after array repeat count.')
                return ArrayRepeatExpression(elements[0], count)
            while self._match(',') and not self._check(']'):
                elements.append(self._expression())
        self._consume(']', 'Expected ] after array literal elements.')
        return ArrayLiteralExpression(elements)

    def _struct_literal_expression(self, type_ref: TypeReference) -> StructLiteralExpression:
        fields: list[StructLiteralField] = []
        if not self._check('}'):
            while True:
                name = self._identifier_value('Expected struct literal field name.')
                self._consume('=', 'Expected = after struct literal field name.')
                fields.append(StructLiteralField(name, self._expression()))
                if not (self._match(',') or self._match(';')):
                    break
                if self._check('}'):
                    break
        self._consume('}', 'Expected } after struct literal fields.')
        return StructLiteralExpression(type_ref, fields)

    def _finish_function_call(self, function_name: str) -> FunctionCall:
        if function_name in {'sizeof', 'alignof'} or function_name.endswith('.cast'):
            return FunctionCall(function_name, self._finish_type_query_argument_list(function_name))
        return FunctionCall(function_name, self._finish_argument_list('function'))

    def _finish_type_query_argument_list(self, function_name: str) -> list[Expression]:
        if self._check(')'):
            raise self._error(self._peek(), f'{function_name} expects one type argument.')

        type_ref = self._type_reference()
        if self._match(','):
            raise self._error(self._previous(), f'{function_name} expects exactly one type argument.')
        self._consume(')', f'Expected ) after {function_name} type argument.')
        return [TypeExpression(type_ref, span=type_ref.span)]

    def _type_binding_initializer(self) -> Expression:
        """Read a type binding initializer.

        Spellings only type syntax has (slice, borrow and raw pointer types, and
        the `bool` keyword) are read as a type; any other is a comptime expression, which covers type
        names, generic instantiations, arrays and `Union(...)`.
        """
        start = self.current
        if self._can_start_type_reference():
            try:
                candidate = self._speculative_type_reference()
            except ParseError:
                pass
            else:
                if self._check(';') and (
                    candidate.is_slice or candidate.borrow is not None
                    or candidate.pointer_mode is not None or candidate.name == 'bool'
                ):
                    return TypeExpression(candidate, span=candidate.span)
            self.current = start
        return self._expression()

    def _finish_argument_list(self, owner: str) -> list[Expression]:
        parameters: list[Expression] = []

        if not self._check(')'):
            while True:
                start = self.current
                type_argument = None
                if self._can_start_type_reference():
                    try:
                        candidate = self._speculative_type_reference()
                        if self._check(',', ')') and (
                            candidate.pointer_mode is not None or candidate.is_slice
                            or (candidate.name == 'bool' and not candidate.arguments)
                        ):
                            type_argument = TypeExpression(candidate, span=candidate.span)
                    except ParseError:
                        pass
                    if type_argument is None:
                        self.current = start
                parameters.append(type_argument if type_argument is not None else self._expression())
                if not self._match(','):
                    break

        self._consume(')', f'Expected ) after {owner} arguments.')
        return parameters

    def _name(self) -> str:
        parts = [self._identifier_value('Expected name.')]
        while self._match('.'):
            parts.append(self._identifier_value('Expected field name after dot.'))
        return '.'.join(parts)

    def _formatted_string_expression(
        self, raw: str, token: Token
    ) -> FormattedStringExpression:
        parts: list[object] = []
        text: list[str] = []
        index = 0

        while index < len(raw):
            char = raw[index]
            if char == '{':
                if index + 1 < len(raw) and raw[index + 1] == '{':
                    text.append('{')
                    index += 2
                    continue
                if text:
                    parts.append(''.join(text))
                    text = []
                end = self._formatted_expression_end(raw, index + 1, token)
                expression_source = raw[index + 1:end].strip()
                if not expression_source:
                    raise ParseError(
                        f'Expected expression in formatted string at {token.line}:{token.column}.',
                        token.span,
                    )
                parts.append(self._parse_embedded_expression(expression_source, token))
                index = end + 1
                continue

            if char == '}':
                if index + 1 < len(raw) and raw[index + 1] == '}':
                    text.append('}')
                    index += 2
                    continue
                raise ParseError(
                    f'Unmatched }} in formatted string at {token.line}:{token.column}.',
                    token.span,
                )

            if char == '\\':
                decoded, index = self._decode_string_escape(raw, index, token)
                text.append(decoded)
                continue

            text.append(char)
            index += 1

        if text:
            parts.append(''.join(text))
        return FormattedStringExpression(parts)

    def _formatted_expression_end(self, raw: str, start: int, token: Token) -> int:
        index = start
        paren_depth = 0
        brace_depth = 0
        while index < len(raw):
            char = raw[index]
            if char == '"':
                index = self._skip_embedded_string(raw, index, token)
                continue
            if char == '(':
                paren_depth += 1
            elif char == ')':
                if paren_depth > 0:
                    paren_depth -= 1
            elif char == '{':
                brace_depth += 1
            elif char == '}':
                if brace_depth > 0:
                    brace_depth -= 1
                elif paren_depth == 0:
                    return index
            index += 1

        raise ParseError(f'Unterminated formatted expression at {token.line}:{token.column}.', token.span)

    def _skip_embedded_string(self, raw: str, start: int, token: Token) -> int:
        index = start + 1
        while index < len(raw):
            char = raw[index]
            if char == '"':
                return index + 1
            if char == '\\':
                index += 2
            else:
                index += 1
        raise ParseError(f'Unterminated string in formatted expression at {token.line}:{token.column}.', token.span)

    def _decode_string_escape(self, raw: str, index: int, token: Token) -> tuple[str, int]:
        escapes = {
            '"': '"',
            '\\': '\\',
            'n': '\n',
            'r': '\r',
            't': '\t',
            '0': '\0',
        }
        if index + 1 >= len(raw):
            raise ParseError(f'Unterminated escape in formatted string at {token.line}:{token.column}.', token.span)
        escaped = raw[index + 1]
        if escaped not in escapes:
            raise ParseError(
                f'Unknown escape sequence "\\{escaped}" in formatted string at {token.line}:{token.column}.',
                token.span,
            )
        return escapes[escaped], index + 2

    def _parse_embedded_expression(self, source: str, token: Token) -> Expression:
        parser = Parser(Lexer(source).tokenize())
        expression = parser._expression()
        if not parser._check('EOF'):
            raise ParseError(
                f'Expected end of formatted expression at {token.line}:{token.column}.',
                token.span,
            )
        return expression

    def _print_label(self, expression: Expression) -> str:
        if type(expression) is LiteralExpression:
            if expression.type == 'str':
                return f'"{expression.value}"'
            return str(expression.value)
        if type(expression) is FormattedStringExpression:
            return 'f"..."'
        if type(expression) is VariableExpression:
            return expression.name
        if type(expression) is CompositeExpression:
            return (
                f'{self._print_label(expression.left)} '
                f'{expression.operator} '
                f'{self._print_label(expression.right)}'
            )
        if type(expression) is UnaryExpression:
            return f'{expression.operator}{self._print_label(expression.expr)}'
        if type(expression) is FunctionCall:
            arguments = ', '.join(self._print_label(argument) for argument in expression.parameters)
            return f'{expression.function_name}({arguments})'
        if type(expression) is CatchExpression:
            arms = []
            for arm in expression.arms:
                head = ', '.join(self._type_name_label(error) for error in arm.error_types) or '_'
                fallback = (self._print_label(arm.value) if arm.value is not None
                            else type(arm.body[-1]).__name__.lower())
                arms.append(f'{head} => {fallback}')
            return f'{self._print_label(expression.call)} catch {", ".join(arms)}'
        if type(expression) is TypeExpression:
            return self._type_name_label(expression.type_ref)
        if type(expression) is StructLiteralExpression:
            fields = ', '.join(
                f'{field.name} = {self._print_label(field.expr)}'
                for field in expression.fields
            )
            return f'{self._type_name_label(expression.type_ref)} {{{fields}}}'
        if type(expression) is BorrowExpression:
            return f'&{expression.mode} {self._print_label(expression.expr)}'
        if type(expression) is IndexExpression:
            return f'{self._print_label(expression.target)}[{self._print_label(expression.index)}]'
        if type(expression) is SliceExpression:
            start = '' if expression.start is None else self._print_label(expression.start)
            end = '' if expression.end is None else self._print_label(expression.end)
            return f'{self._print_label(expression.target)}[{start}..{end}]'
        return '<expr>'

    def _type_name_label(self, type_ref: TypeReference) -> str:
        name = type_ref.name
        if type_ref.arguments:
            arguments = ', '.join(
                self._type_name_label(argument)
                if type(argument) is TypeReference
                else self._print_label(argument)
                for argument in type_ref.arguments
            )
            name = f'{name}({arguments})'
        if type_ref.array_size is not None:
            name = f'{name}[{self._print_label(type_ref.array_size)}]'
        elif type_ref.is_slice:
            name = f'{name}[]'
        if type_ref.borrow is not None:
            name = f'&{type_ref.borrow} {name}'
        return name

    def _identifier_value(self, message: str) -> str:
        token = self._consume('IDENT', message)
        if token.value in self.KEYWORDS:
            raise self._error(token, f'Keyword {token.value!r} cannot be used as a name.')
        return token.value

    def _type_name_value(self, message: str) -> str:
        parts = [self._type_identifier_value(message)]
        while self._match('.'):
            parts.append(self._type_identifier_value('Expected type name after dot.'))
        return '.'.join(parts)

    def _type_identifier_value(self, message: str) -> str:
        token = self._consume('IDENT', message)
        if token.value in self.KEYWORDS and token.value != 'bool':
            raise self._error(token, f'Keyword {token.value!r} cannot be used as a type.')
        return token.value

    def _check_statement_keyword(self) -> bool:
        return self._check('IDENT') and self._peek().value in self.STATEMENT_KEYWORDS

    def _check_special_method_name(self) -> bool:
        # Only constructors omit the return type; `deinit` is an ordinary method.
        return self._check('IDENT') and self._peek().value == 'init'

    def _matching_paren_is_followed_by_function_suffix(self) -> bool:
        depth = 0
        index = self.current
        while index < len(self.tokens):
            token = self.tokens[index]
            if token.kind == '(':
                depth += 1
            elif token.kind == ')':
                depth -= 1
                if depth == 0:
                    if index + 1 >= len(self.tokens):
                        return False
                    following = self.tokens[index + 1]
                    return following.kind == '{' or (
                        following.kind == 'IDENT' and following.value == 'raises'
                    )
            index += 1
        return False

    def _check_keyword(self, keyword: str) -> bool:
        return self._check('IDENT') and self._peek().value == keyword

    def _match_keyword(self, keyword: str) -> bool:
        if self._check_keyword(keyword):
            self._advance()
            return True
        return False

    def _match(self, *kinds: str) -> bool:
        if self._check(*kinds):
            self._advance()
            return True
        return False

    def _consume(self, kind: str, message: str) -> Token:
        if self._check(kind):
            return self._advance()
        raise self._error(self._peek(), message)

    def _check(self, *kinds: str) -> bool:
        return self._peek().kind in kinds

    def _check_next(self, kind: str) -> bool:
        if self.current + 1 >= len(self.tokens):
            return False
        return self.tokens[self.current + 1].kind == kind

    def _advance(self) -> Token:
        if not self._check('EOF'):
            self.current += 1
        return self._previous()

    def _peek(self) -> Token:
        return self.tokens[self.current]

    def _previous(self) -> Token:
        return self.tokens[self.current - 1]

    def _error(self, token: Token, message: str) -> ParseError:
        if token.kind == 'EOF':
            return ParseError(
                f'{message} Reached end of input at {token.line}:{token.column}.',
                token.span,
            )
        return ParseError(
            f'{message} Found {token.value!r} at {token.line}:{token.column}.',
            token.span,
        )


class RecoveringParser(Parser):
    RECOVERY_KEYWORDS = {
        'catch', 'comptime', 'elif', 'else', 'extern', 'for', 'if', 'import',
        'interface', 'match', 'module', 'print', 'pub', 'raise', 'rethrow', 'return',
        'struct', 'try', 'union', 'unsafe', 'use', 'view', 'while',
    }

    def __init__(
        self,
        tokens: list[Token],
        diagnostics: list[ParseDiagnostic],
        max_diagnostics: int,
    ) -> None:
        super().__init__(tokens)
        self.diagnostics = diagnostics
        self.max_diagnostics = max_diagnostics
        self._diagnostic_offsets = {
            item.span.start_offset for item in diagnostics if item.span is not None
        }
        self.limit_reached = len(diagnostics) >= max_diagnostics
        self._speculative_depth = 0

    def parse(self) -> list[Statement]:
        statements: list[Statement] = []
        while not self._check('EOF') and not self.limit_reached:
            start = self.current
            start_token = self._peek()
            try:
                statements.append(self._declaration())
            except ParseError as err:
                self._record(err)
                self._synchronize(in_block=False, start=start)
                statements.append(self._invalid_statement(err, start_token))
        return statements

    def _function_parameters(self) -> list[VariableDeclaration]:
        return self._recover_parameter_list('Expected ) after function parameters.')

    def _recover_parameter_list(self, closing_message: str) -> list[VariableDeclaration]:
        parameters: list[VariableDeclaration] = []
        while not self._check(')', ';', '}', 'EOF') and not self.limit_reached:
            start = self.current
            try:
                parameters.append(self._parameter())
            except ParseError as err:
                self._record(err)
                self._synchronize_list({',', ')', ';', '}'}, start)
            if not self._match(','):
                break
        if self._check(')'):
            self._advance()
        elif not self.limit_reached:
            self._record(self._error(self._peek(), closing_message))
        return parameters

    def _import_symbols(self) -> list[str]:
        symbols: list[str] = []
        while not self._check('}', 'EOF') and not self.limit_reached:
            start = self.current
            try:
                symbols.append(self._identifier_value('Expected imported symbol name.'))
            except ParseError as err:
                self._record(err)
                self._synchronize_list({',', '}'}, start)
            if not self._match(','):
                break
        self._consume('}', 'Expected } after imported symbols.')
        return symbols

    def _type_declaration(self) -> TypeDeclaration:
        name = self._identifier_value('Expected struct name.')
        parameters: list[VariableDeclaration] = []
        if self._match('('):
            parameters = self._recover_parameter_list(
                'Expected ) after struct parameters.'
            )
        self._consume('{', 'Expected { before struct members.')
        fields: list[VariableDeclaration] = []
        methods: list[FunctionDeclaration] = []
        while not self._check('}', 'EOF') and not self.limit_reached:
            start = self.current
            member_start = self._peek()
            try:
                member_comptime = self._match_keyword('comptime')
                if self._check_special_method_name() and self._check_next('('):
                    member_name = self._identifier_value('Expected method name.')
                    self._consume('(', f'Expected ( after {member_name}.')
                    method = self._with_span(
                        self._finish_function_declaration(
                            member_name, TypeReference('void'), member_comptime
                        ),
                        member_start,
                    )
                    methods.append(self._method_declaration(name, method))
                    continue
                member_type = self._type_reference()
                member_name = self._identifier_value('Expected member name.')
                if self._match('('):
                    method = self._with_span(
                        self._finish_function_declaration(
                            member_name, member_type, member_comptime
                        ),
                        member_start,
                    )
                    methods.append(self._method_declaration(name, method))
                    continue
                self._consume(';', 'Expected ; after field declaration.')
                fields.append(self._with_span(
                    VariableDeclaration(
                        member_name, member_type, comptime=member_comptime
                    ),
                    member_start,
                ))
            except ParseError as err:
                self._record(err)
                self._synchronize(
                    in_block=True, start=start, stop_at_declaration=False
                )
        if self._check('}'):
            self._advance()
        elif not self.limit_reached:
            self._record(self._error(self._peek(), 'Expected } after struct members.'))
        self._match(';')
        return TypeDeclaration(name, fields, parameters, methods)

    def _enum_declaration(self) -> EnumDeclaration:
        name = self._identifier_value('Expected union name.')
        parameters: list[VariableDeclaration] = []
        if self._match('('):
            parameters = self._recover_parameter_list(
                'Expected ) after union parameters.'
            )
        self._consume('{', 'Expected { before union variants.')
        variants: list[EnumVariant] = []
        methods: list[FunctionDeclaration] = []
        while not self._check('}', 'EOF') and not self.limit_reached:
            start_index = self.current
            start = self._peek()
            try:
                if self._check('IDENT') and (
                    self._check_next(';') or self._check_next('(')
                ):
                    variant_name = self._identifier_value('Expected variant name.')
                    payload: list[VariableDeclaration] = []
                    if self._match('('):
                        payload = self._recover_parameter_list(
                            'Expected ) after variant payload.'
                        )
                    self._consume(';', 'Expected ; after union variant.')
                    variants.append(
                        self._with_span(EnumVariant(variant_name, payload), start)
                    )
                    continue
                return_type = self._type_reference()
                method_name = self._identifier_value('Expected union method name.')
                self._consume('(', f'Expected ( after {method_name}.')
                method = self._with_span(
                    self._finish_function_declaration(
                        method_name, return_type, False, False
                    ),
                    start,
                )
                methods.append(self._method_declaration(name, method))
            except ParseError as err:
                self._record(err)
                self._synchronize(
                    in_block=True,
                    start=start_index,
                    stop_at_declaration=False,
                )
        if self._check('}'):
            self._advance()
        elif not self.limit_reached:
            self._record(self._error(self._peek(), 'Expected } after union declaration.'))
        self._match(';')
        return EnumDeclaration(name, variants, parameters, methods)

    def _view_declaration(self) -> ViewDeclaration:
        name = self._identifier_value('Expected view name.')
        self._consume('{', 'Expected { before view fields.')
        fields: list[ViewField] = []
        while not self._check('}', 'EOF') and not self.limit_reached:
            start = self.current
            field_start = self._peek()
            try:
                mode = self._borrow_mode('in view field declaration')
                field_type = self._type_reference()
                field_name = self._identifier_value('Expected view field name.')
                self._consume(';', 'Expected ; after view field declaration.')
                fields.append(self._with_span(
                    ViewField(field_name, field_type, mode), field_start
                ))
            except ParseError as err:
                self._record(err)
                self._synchronize(
                    in_block=True, start=start, stop_at_declaration=False
                )
        if self._check('}'):
            self._advance()
        elif not self.limit_reached:
            self._record(self._error(self._peek(), 'Expected } after view fields.'))
        self._match(';')
        return ViewDeclaration(name, fields)

    def _block(self) -> list[Statement]:
        self._consume('{', 'Expected { before block.')
        statements: list[Statement] = []
        while not self._check('}', 'EOF') and not self.limit_reached:
            start = self.current
            start_token = self._peek()
            try:
                statements.append(self._declaration())
            except ParseError as err:
                self._record(err)
                self._synchronize(in_block=True, start=start)
                statements.append(self._invalid_statement(err, start_token))
        if self._check('}'):
            self._advance()
        elif not self.limit_reached:
            self._record(self._error(self._peek(), 'Expected } after block.'))
        return statements

    def _expression(self) -> Expression:
        if self._speculative_depth:
            return super()._expression()
        start = self.current
        start_token = self._peek()
        try:
            return super()._expression()
        except ParseError as err:
            self._record(err)
            self._synchronize_expression(start)
            end_token = self._previous() if self.current > start else start_token
            return InvalidExpression(
                err.message,
                span=self._span_from_tokens(start_token, end_token),
            )

    def _speculative_type_reference(self) -> TypeReference:
        self._speculative_depth += 1
        try:
            return self._type_reference()
        finally:
            self._speculative_depth -= 1

    def _record(self, err: ParseError) -> None:
        offset = err.span.start_offset if err.span is not None else None
        if offset is None or offset not in self._diagnostic_offsets:
            self.diagnostics.append(ParseDiagnostic(err.message, err.span))
            if offset is not None:
                self._diagnostic_offsets.add(offset)
        if len(self.diagnostics) >= self.max_diagnostics:
            self.limit_reached = True

    def _invalid_statement(
        self, err: ParseError, start_token: Token
    ) -> InvalidStatement:
        end_token = self._previous() if self.current > 0 else start_token
        return InvalidStatement(
            err.message,
            span=self._span_from_tokens(start_token, end_token),
        )

    def _synchronize(
        self, *, in_block: bool, start: int, stop_at_declaration: bool = True
    ) -> None:
        parens = brackets = braces = 0
        while not self._check('EOF'):
            token = self._peek()
            kind = token.kind
            if parens == brackets == braces == 0:
                if kind == ';':
                    self._advance()
                    return
                if in_block and kind == '}':
                    return
                if (
                    self.current > start
                    and kind == 'IDENT'
                    and token.value in self.RECOVERY_KEYWORDS
                ):
                    return
                if (
                    stop_at_declaration
                    and
                    self.current > start
                    and kind == 'IDENT'
                    and self.current + 1 < len(self.tokens)
                    and self.tokens[self.current + 1].kind == 'IDENT'
                ):
                    return
            if kind == '(':
                parens += 1
            elif kind == '[':
                brackets += 1
            elif kind == '{':
                braces += 1
            elif kind == ')':
                if parens == 0:
                    return
                parens -= 1
            elif kind == ']':
                if brackets == 0:
                    return
                brackets -= 1
            elif kind == '}':
                if braces == 0:
                    return
                braces -= 1
                if braces == 0 and not in_block:
                    self._advance()
                    return
            self._advance()
        if self.current == start and not self._check('EOF'):
            self._advance()

    def _synchronize_expression(self, start: int) -> None:
        parens = brackets = braces = 0
        while not self._check('EOF'):
            kind = self._peek().kind
            if parens == brackets == braces == 0 and kind in {';', ',', ')', ']', '}'}:
                return
            if kind == '(':
                parens += 1
            elif kind == '[':
                brackets += 1
            elif kind == '{':
                braces += 1
            elif kind == ')':
                if parens == 0:
                    return
                parens -= 1
            elif kind == ']':
                if brackets == 0:
                    return
                brackets -= 1
            elif kind == '}':
                if braces == 0:
                    return
                braces -= 1
            self._advance()
        if self.current == start and not self._check('EOF'):
            self._advance()

    def _synchronize_list(self, terminators: set[str], start: int) -> None:
        parens = brackets = braces = 0
        while not self._check('EOF'):
            kind = self._peek().kind
            if parens == brackets == braces == 0 and kind in terminators:
                return
            if kind == '(':
                parens += 1
            elif kind == '[':
                brackets += 1
            elif kind == '{':
                braces += 1
            elif kind == ')' and parens:
                parens -= 1
            elif kind == ']' and brackets:
                brackets -= 1
            elif kind == '}' and braces:
                braces -= 1
            self._advance()
        if self.current == start and not self._check('EOF'):
            self._advance()


def parse(
    source: str, source_path: str | Path | None = None
) -> list[Statement]:
    return Parser(Lexer(source, source_path=source_path).tokenize()).parse()


def parse_recovering(
    source: str,
    source_path: str | Path | None = None,
    max_diagnostics: int = 20,
) -> ParseResult:
    if max_diagnostics < 1:
        raise ValueError('max_diagnostics must be at least 1.')
    diagnostics: list[ParseDiagnostic] = []
    lexer = Lexer(source, source_path=source_path)
    tokens = lexer.tokenize_recovering(diagnostics, max_diagnostics)
    parser = RecoveringParser(tokens, diagnostics, max_diagnostics)
    statements = parser.parse()
    if parser.limit_reached:
        eof = tokens[-1].span
        diagnostics.append(ParseDiagnostic(
            f'Too many syntax errors; stopped after {max_diagnostics} diagnostics.',
            eof,
        ))
    return ParseResult(statements, diagnostics)
