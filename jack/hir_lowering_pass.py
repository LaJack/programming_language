from __future__ import annotations

import copy
from contextlib import contextmanager
from dataclasses import replace
from typing import Callable, Iterator

try:
    from .ast_nodes import MemberExpression
    from .borrow_modes import borrow_mode_can_read
    from .builtin_types import is_builtin_type
    from .compile_time_pass import ComptimeEffects, apply_compile_time_pass
    from .ast_nodes import (
        Assignment,
        BorrowExpression,
        CatchClause,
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
        ImportDeclaration,
        ImplementationDeclaration,
        IndexExpression,
        InterfaceDeclaration,
        LiteralExpression,
        Match,
        ModuleDeclaration,
        MoveExpression,
        Print,
        Raise,
        Rethrow,
        Return,
        SliceExpression,
        SourceSpan,
        Statement,
        ArrayLiteralExpression,
        ArrayRepeatExpression,
        StructLiteralExpression,
        StructLiteralField,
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
        While,
    )
    from .hir_nodes import (
        HIRAssignment,
        HIRBorrowExpression,
        HIRCallExpression,
        HIRCallTarget,
        HIRCatchClause,
        HIRCompositeExpression,
        HIRUnaryExpression,
        HIRDereferenceExpression,
        HIRDeclaration,
        HIREnumConstructExpression,
        HIREnumDeclaration,
        HIREnumVariant,
        HIRExpression,
        HIRExpressionStatement,
        HIRFieldAccessExpression,
        HIRFor,
        HIRFormattedStringExpression,
        HIRFunctionDeclaration,
        HIRGlobalVariable,
        HIRIf,
        HIRIfBranch,
        HIRImportDeclaration,
        HIRIndexExpression,
        HIRInitializedSliceExpression,
        HIRLiteralExpression,
        HIRMatch,
        HIRMatchArm,
        HIRMatchBinding,
        HIRMaybeUninitBorrowExpression,
        HIRMaybeUninitTakeExpression,
        HIRMaybeUninitWriteExpression,
        HIRModuleDeclaration,
        HIRMoveExpression,
        HIRPointerCastExpression,
        HIRPointerOffsetExpression,
        HIRPrint,
        HIRProgram,
        HIRRawAddressExpression,
        HIRRaise,
        HIRRethrow,
        HIRReturn,
        HIRSliceExpression,
        HIRStatement,
        HIRArrayLiteralExpression,
        HIRArrayRepeatExpression,
        HIRStructLiteralExpression,
        HIRStructLiteralField,
        HIRTry,
        HIRDefer,
        HIRUnsafeBlock,
        HIRBlock,
        HIRSequence,
        HIRTypeDeclaration,
        HIRVariableDeclaration,
        HIRVariableExpression,
        HIRVariableSymbol,
        HIRViewDeclaration,
        HIRViewFieldSymbol,
        HIRWhile,
    )
    from .semantic_pass import SemanticError, SemanticPass, SemanticScope, SymbolInfo
except ImportError:
    from ast_nodes import MemberExpression
    from borrow_modes import borrow_mode_can_read
    from builtin_types import is_builtin_type
    from compile_time_pass import ComptimeEffects, apply_compile_time_pass
    from ast_nodes import (
        Assignment,
        BorrowExpression,
        CatchClause,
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
        ImportDeclaration,
        ImplementationDeclaration,
        IndexExpression,
        InterfaceDeclaration,
        LiteralExpression,
        Match,
        ModuleDeclaration,
        MoveExpression,
        Print,
        Raise,
        Rethrow,
        Return,
        SliceExpression,
        SourceSpan,
        Statement,
        ArrayLiteralExpression,
        ArrayRepeatExpression,
        StructLiteralExpression,
        StructLiteralField,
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
        While,
    )
    from hir_nodes import (
        HIRAssignment,
        HIRBorrowExpression,
        HIRCallExpression,
        HIRCallTarget,
        HIRCatchClause,
        HIRCompositeExpression,
        HIRUnaryExpression,
        HIRDereferenceExpression,
        HIRDeclaration,
        HIREnumConstructExpression,
        HIREnumDeclaration,
        HIREnumVariant,
        HIRExpression,
        HIRExpressionStatement,
        HIRFieldAccessExpression,
        HIRFor,
        HIRFormattedStringExpression,
        HIRFunctionDeclaration,
        HIRGlobalVariable,
        HIRIf,
        HIRIfBranch,
        HIRImportDeclaration,
        HIRIndexExpression,
        HIRInitializedSliceExpression,
        HIRLiteralExpression,
        HIRMatch,
        HIRMatchArm,
        HIRMatchBinding,
        HIRMaybeUninitBorrowExpression,
        HIRMaybeUninitTakeExpression,
        HIRMaybeUninitWriteExpression,
        HIRModuleDeclaration,
        HIRMoveExpression,
        HIRPointerCastExpression,
        HIRPointerOffsetExpression,
        HIRPrint,
        HIRProgram,
        HIRRawAddressExpression,
        HIRRaise,
        HIRRethrow,
        HIRReturn,
        HIRSliceExpression,
        HIRStatement,
        HIRArrayLiteralExpression,
        HIRArrayRepeatExpression,
        HIRStructLiteralExpression,
        HIRStructLiteralField,
        HIRTry,
        HIRDefer,
        HIRUnsafeBlock,
        HIRBlock,
        HIRSequence,
        HIRTypeDeclaration,
        HIRVariableDeclaration,
        HIRVariableExpression,
        HIRVariableSymbol,
        HIRViewDeclaration,
        HIRViewFieldSymbol,
        HIRWhile,
    )
    from semantic_pass import SemanticError, SemanticPass, SemanticScope, SymbolInfo


class HIRLoweringError(Exception):
    def __init__(self, message: str, span: SourceSpan | None = None) -> None:
        super().__init__(message)
        self.message = message
        self.span = span


def lower_to_hir(ast: list[Statement]) -> HIRProgram:
    return HIRLoweringPass().lower(ast)


def compile_to_hir(
    ast: list[Statement],
    print_handler: Callable[[str], None] | None = print,
    externs: dict[str, object] | None = None,
    effects: ComptimeEffects | None = None,
) -> HIRProgram:
    runtime_ast = apply_compile_time_pass(
        ast,
        print_handler=print_handler,
        externs=externs,
        effects=effects,
    )
    return lower_to_hir(runtime_ast)


class HIRLoweringPass(SemanticPass):
    def __init__(self) -> None:
        super().__init__()
        self.copy_helper_names: dict[str, str] = {}
        self.copy_helper_results: dict[str, str] = {}
        self.entry_function: FunctionDeclaration | None = None
        self.match_temporary_counter = 0
        self.shadow_counter = 0
        self.expression_temporary_counter = 0
        self.expression_preludes: list[list[HIRStatement]] = []
        self.lowering_return_type: TypeReference | None = None

    def lower(self, ast: list[Statement]) -> HIRProgram:
        self.validate(ast)
        helpers = self._install_copy_helpers(ast)
        declarations: list[HIRDeclaration] = []
        body: list[HIRStatement] = []
        top_level: list[HIRStatement] = []
        entry_module = self._entry_module(ast)
        self.entry_function = self._validate_entry_function(ast, entry_module)
        module_dependencies = self._module_dependencies(ast, entry_module)
        for statement in [*ast, *helpers]:
            if type(statement).__name__ in {'InterfaceDeclaration', 'ImplementationDeclaration'}:
                continue
            if self._is_top_level_declaration(statement):
                if type(statement) is VariableDeclaration:
                    declaration, initialization = self._global_variable_declaration(
                        statement
                    )
                    declaration = self._record_statement(statement, declaration)
                    declarations.append(declaration)
                    top_level.append(declaration)
                    if initialization is not None:
                        body.append(initialization)
                        top_level.append(initialization)
                    continue
                declaration = self._declaration(statement)
                declaration = self._record_statement(statement, declaration)
                declarations.append(declaration)
                top_level.append(declaration)
                continue
            with self._statement_context(statement):
                lowered = self._record_statement(
                    statement,
                    self._statement(statement, self.global_scope),
                )
                body.append(lowered)
                top_level.append(lowered)
        return HIRProgram(
            declarations=declarations,
            body=body,
            top_level=top_level,
            entry_module=entry_module,
            entry_function_name=(
                '$jack$user$main' if self.entry_function is not None else None
            ),
            module_dependencies=module_dependencies,
        )

    def _global_variable_declaration(
        self, statement: VariableDeclaration
    ) -> tuple[HIRGlobalVariable, HIRStatement | None]:
        self.expression_preludes.append([])
        try:
            with self._statement_context(statement):
                lowered = self._variable_declaration(
                    statement, self.global_scope, top_level=True
                )
            prelude = self.expression_preludes[-1]
        finally:
            self.expression_preludes.pop()
        declaration = HIRGlobalVariable(
            symbol=lowered.symbol,
            initializer=(None if prelude else lowered.initializer),
            constructor_call=(None if prelude else lowered.constructor_call),
            span=statement.span,
        )
        if not prelude:
            return declaration, None
        initialization: list[HIRStatement] = [*prelude]
        if lowered.initializer is not None:
            initialization.append(HIRAssignment(
                target=HIRVariableExpression(
                    name=lowered.symbol.name,
                    type_ref=self._copy_type(lowered.symbol.type_ref),
                    read_type=self._read_type(lowered.symbol.type_ref),
                    span=statement.span,
                ),
                expr=lowered.initializer,
                target_type=self._copy_type(lowered.symbol.type_ref),
                span=statement.span,
            ))
        if lowered.constructor_call is not None:
            initialization.append(HIRExpressionStatement(
                expr=lowered.constructor_call, span=statement.span
            ))
        return declaration, HIRBlock(body=initialization, span=statement.span)

    def _validate_entry_function(
        self, ast: list[Statement], entry_module: str | None
    ) -> FunctionDeclaration | None:
        # Direct AST/HIR APIs have no project entry module and keep ordinary
        # functions named main for compatibility. The module loader assigns a
        # concrete owner when compiling an executable entry file.
        if entry_module is None:
            return None
        candidates = [
            statement for statement in ast
            if isinstance(statement, FunctionDeclaration)
            and statement.module_name == entry_module
            and (statement.source_name or statement.name) == 'main'
        ]
        if not candidates:
            return None
        declaration = candidates[0]
        invalid = (
            declaration.extern
            or declaration.raises
            or declaration.return_type.name != 'i32'
            or declaration.return_type.borrow is not None
            or declaration.return_type.array_size is not None
            or len(declaration.parameters) != 1
        )
        if not invalid:
            parameter = declaration.parameters[0]
            invalid = not (
                parameter.type.name == 'str'
                and parameter.type.is_slice
                and parameter.type.borrow == 'in'
                and parameter.passing_mode == 'copy'
                and not parameter.comptime
            )
        if invalid:
            raise HIRLoweringError(
                'Program entry point must have signature "i32 main(&in str[] arguments)" and cannot be extern or raise.',
                declaration.span,
            )
        runtime_statement = next(
            (
                statement for statement in ast
                if statement.module_name == entry_module
                and not self._is_top_level_declaration(statement)
            ),
            None,
        )
        if runtime_statement is not None:
            raise HIRLoweringError(
                'A typed main cannot coexist with runtime top-level statements.',
                runtime_statement.span,
            )
        return declaration

    def _install_copy_helpers(
        self, ast: list[Statement]
    ) -> list[Statement]:
        helpers: list[Statement] = []
        for type_decl in self.types.values():
            method = next(
                (
                    candidate for candidate in type_decl.methods
                    if candidate.interface_name == 'Copyable'
                    and candidate.name == 'Copyable$init'
                ),
                None,
            )
            if method is None:
                continue
            helper_name = f'$jack$copy${type_decl.name}'
            self.copy_helper_names[type_decl.name] = helper_name
            source_type = TypeReference(type_decl.name, borrow='in')
            helper = FunctionDeclaration(
                helper_name,
                [VariableDeclaration('source', source_type)],
                [
                    VariableDeclaration('destination', TypeReference(type_decl.name)),
                    FunctionCall(
                        'destination.Copyable$init',
                        [VariableExpression('source')],
                    ),
                    Return(VariableExpression('destination')),
                ],
                TypeReference(type_decl.name),
                raises=self._copy_types(method.raises),
                module_name=type_decl.module_name,
                source_name=f'Copyable.init<{type_decl.source_name or type_decl.name}>',
                synthetic=True,
            )
            self._register_copy_helper(helper)
            helpers.append(helper)
        for type_ref in self._array_copy_types(ast):
            key = self._type_name(type_ref)
            helper_name = '$jack$copy$array$' + ''.join(
                character if character.isalnum() else '$' for character in key
            )
            self.copy_helper_names[key] = helper_name
            wrapper_name = '$jack$copy$array$result$' + ''.join(
                character if character.isalnum() else '$' for character in key
            )
            self.copy_helper_results[key] = wrapper_name
            wrapper = TypeDeclaration(
                wrapper_name,
                [VariableDeclaration('value', self._copy_type(type_ref))],
            )
            self.types[wrapper_name] = wrapper
            self.global_scope.declare(
                wrapper_name,
                SymbolInfo('type', TypeReference(wrapper_name)),
            )
            helpers.append(wrapper)
            source_type = self._copy_type(type_ref)
            source_type.borrow = 'in'
            helper = FunctionDeclaration(
                helper_name,
                [VariableDeclaration('source', source_type)],
                [Return(StructLiteralExpression(
                    TypeReference(wrapper_name),
                    [StructLiteralField('value', ArrayLiteralExpression([
                        IndexExpression(
                            VariableExpression('source'),
                            LiteralExpression(index, 'usize'),
                        )
                        for index in range(self._copy_array_size(type_ref))
                    ]))],
                ))],
                TypeReference(wrapper_name),
                synthetic=True,
            )
            self._register_copy_helper(helper)
            helpers.append(helper)
        return helpers

    def _copy_array_size(self, type_ref: TypeReference) -> int:
        size = type_ref.array_size
        if type(size) is LiteralExpression:
            return int(size.value)
        if type(size) is int:
            return size
        raise HIRLoweringError(
            f'Custom-copy array "{self._type_name(type_ref)}" needs a literal size.',
            type_ref.span,
        )

    def _register_copy_helper(self, helper: FunctionDeclaration) -> None:
        self.functions[helper.name] = helper
        self.global_scope.declare(
            helper.name,
            SymbolInfo(
                'function', helper.return_type,
                module_name=helper.module_name,
                source_name=helper.source_name or helper.name,
            ),
        )

    def _array_copy_types(self, ast: list[Statement]) -> list[TypeReference]:
        found: dict[str, TypeReference] = {}
        seen: set[int] = set()

        def visit(value: object) -> None:
            if value is None or isinstance(value, (str, int, float, bool, SourceSpan)):
                return
            identity = id(value)
            if identity in seen:
                return
            seen.add(identity)
            if type(value) is TypeReference:
                if value.array_size is not None:
                    element = self._element_type(value)
                    if self._type_name(element) in self.copy_helper_names:
                        found.setdefault(self._type_name(value), self._copy_type(value))
                for argument in value.arguments:
                    visit(argument)
                visit(value.array_size)
                return
            if isinstance(value, (list, tuple)):
                for item in value:
                    visit(item)
                return
            if hasattr(value, '__dict__'):
                for item in vars(value).values():
                    visit(item)

        visit(ast)
        return [found[key] for key in sorted(found)]

    def _is_top_level_declaration(self, statement: Statement) -> bool:
        return type(statement) in {
            ModuleDeclaration,
            ImportDeclaration,
            InterfaceDeclaration,
            ImplementationDeclaration,
            TypeDeclaration,
            EnumDeclaration,
            ViewDeclaration,
            FunctionDeclaration,
            VariableDeclaration,
        }

    def _declaration(self, statement: Statement) -> HIRDeclaration:
        if type(statement) is ModuleDeclaration:
            return HIRModuleDeclaration(name=statement.name, span=statement.span)
        if type(statement) is ImportDeclaration:
            return HIRImportDeclaration(
                module_name=statement.module_name,
                alias=statement.alias,
                symbols=copy.deepcopy(statement.symbols),
                span=statement.span,
            )
        if type(statement) is TypeDeclaration:
            return self._type_declaration(statement)
        if type(statement) is EnumDeclaration:
            return self._enum_declaration(statement)
        if type(statement) is ViewDeclaration:
            return self._view_declaration(statement)
        if type(statement) is FunctionDeclaration:
            return self._function_declaration(statement)
        if type(statement) is VariableDeclaration:
            declaration, initialization = self._global_variable_declaration(statement)
            if initialization is not None:
                raise HIRLoweringError(
                    'Global initialization with expression temporaries must be '
                    'lowered through the program startup sequence.', statement.span
                )
            return declaration
        raise HIRLoweringError(
            f'Top-level statement "{type(statement).__name__}" cannot be lowered as a HIR declaration.',
            getattr(statement, 'span', None),
        )

    def _type_declaration(self, declaration: TypeDeclaration) -> HIRTypeDeclaration:
        methods = [
            self._method_declaration(declaration, method)
            for method in declaration.methods
        ]
        return HIRTypeDeclaration(
            name=declaration.name,
            fields=[self._symbol(field) for field in declaration.fields],
            methods=methods,
            public=declaration.public,
            module_name=declaration.module_name,
            source_name=declaration.source_name,
            extern=declaration.extern,
            abi=declaration.abi,
            language_item=declaration.language_item,
            language_item_type=self._copy_type(declaration.language_item_type)
            if declaration.language_item_type is not None else None,
            span=declaration.span,
        )

    def _enum_declaration(self, declaration: EnumDeclaration) -> HIREnumDeclaration:
        return HIREnumDeclaration(
            name=declaration.name,
            variants=[
                HIREnumVariant(
                    name=variant.name,
                    discriminant=index,
                    fields=[self._symbol(parameter) for parameter in variant.parameters],
                    span=variant.span,
                )
                for index, variant in enumerate(declaration.variants)
            ],
            methods=[
                self._method_declaration(declaration, method)
                for method in declaration.methods
            ],
            public=declaration.public,
            module_name=declaration.module_name,
            source_name=declaration.source_name,
            span=declaration.span,
        )

    def _view_declaration(self, declaration: ViewDeclaration) -> HIRViewDeclaration:
        return HIRViewDeclaration(
            name=declaration.name,
            fields=[
                HIRViewFieldSymbol(
                    name=field.name,
                    type_ref=self._copy_type(field.type),
                    mode=field.mode,
                    span=field.span,
                )
                for field in declaration.fields
            ],
            public=declaration.public,
            module_name=declaration.module_name,
            source_name=declaration.source_name,
            span=declaration.span,
        )

    def _function_declaration(
        self, declaration: FunctionDeclaration
    ) -> HIRFunctionDeclaration:
        scope = SemanticScope(self.global_scope)
        for parameter in declaration.parameters:
            scope.declare(
                parameter.name,
                SymbolInfo(
                    'variable',
                    parameter.type,
                    module_name=declaration.module_name,
                    can_return_borrow=self._is_borrow_type(parameter.type),
                ),
            )

        with self._function_context(declaration):
            self.lowering_return_type = declaration.return_type
            body = [] if declaration.extern else self._block(declaration.body, scope)

        return HIRFunctionDeclaration(
            name=(
                '$jack$user$main'
                if declaration is self.entry_function else declaration.name
            ),
            parameters=[self._symbol(parameter) for parameter in declaration.parameters],
            body=body,
            return_type=self._copy_type(declaration.return_type),
            self_parameter=None,
            raises=self._copy_types(declaration.raises),
            raises_inferred=declaration.raises_inferred,
            public=declaration.public,
            module_name=declaration.module_name,
            source_name=declaration.source_name,
            extern=declaration.extern,
            abi=declaration.abi,
            interface_name=declaration.interface_name,
            synthetic=declaration.synthetic,
            unsafe=declaration.unsafe,
            span=declaration.span,
        )

    def _method_declaration(
        self, type_decl: TypeDeclaration, method: FunctionDeclaration
    ) -> HIRFunctionDeclaration:
        scope = SemanticScope(self.global_scope)
        self_parameter = self._hir_method_self_parameter(type_decl, method)
        scope.declare(
            'self',
            SymbolInfo(
                'variable',
                self_parameter.type,
                module_name=type_decl.module_name,
                can_return_borrow=True,
            ),
        )
        for parameter in method.parameters:
            scope.declare(
                parameter.name,
                SymbolInfo(
                    'variable',
                    parameter.type,
                    module_name=type_decl.module_name,
                    can_return_borrow=self._is_borrow_type(parameter.type),
                ),
            )

        with self._method_context(type_decl, method):
            self.lowering_return_type = method.return_type
            body = [] if method.extern else self._block(method.body, scope)

        declaration = HIRFunctionDeclaration(
            name=method.name,
            parameters=[self._symbol(parameter) for parameter in method.parameters],
            body=body,
            return_type=self._copy_type(method.return_type),
            self_parameter=self._symbol(self_parameter),
            raises=self._copy_types(method.raises),
            raises_inferred=method.raises_inferred,
            public=method.public,
            module_name=method.module_name or type_decl.module_name,
            source_name=method.source_name,
            extern=method.extern,
            abi=method.abi,
            interface_name=method.interface_name,
            synthetic=method.synthetic,
            unsafe=method.unsafe,
            span=method.span,
        )
        self._record_statement(method, declaration)
        return declaration

    def _block(
        self, statements: list[Statement], scope: SemanticScope
    ) -> list[HIRStatement]:
        lowered: list[HIRStatement] = []
        for statement in statements:
            lowered.append(
                self._record_statement(statement, self._statement(statement, scope))
            )
        return lowered

    def _record_statement(
        self, source: Statement, statement: HIRStatement
    ) -> HIRStatement:
        statement = replace(
            statement,
            module_name=statement.module_name or source.module_name,
            source_name=statement.source_name or source.source_name,
        )
        return statement

    def _entry_module(self, ast: list[Statement]) -> str | None:
        for statement in reversed(ast):
            if type(statement) not in {ModuleDeclaration, ImportDeclaration}:
                return statement.module_name
        return None

    def _module_dependencies(
        self, ast: list[Statement], entry_module: str | None
    ) -> dict[str | None, list[str]]:
        dependencies: dict[str | None, list[str]] = {}
        for statement in ast:
            module_name = statement.module_name or entry_module
            module_dependencies = dependencies.setdefault(module_name, [])
            for binding in statement.imports:
                if binding.module_name not in module_dependencies:
                    module_dependencies.append(binding.module_name)
        return dependencies

    def _statement(self, statement: Statement, scope: SemanticScope) -> HIRStatement:
        self.expression_preludes.append([])
        try:
            lowered = self._statement_inner(statement, scope)
            prelude = self.expression_preludes[-1]
        finally:
            self.expression_preludes.pop()
        if not prelude:
            return lowered
        if isinstance(lowered, HIRVariableDeclaration):
            declaration = replace(
                lowered,
                initializer=None,
                constructor_call=None,
                initialized=lowered.initialized and lowered.initializer is None,
            )
            initialization: list[HIRStatement] = [*prelude]
            if lowered.initializer is not None:
                initialization.append(HIRAssignment(
                    target=HIRVariableExpression(
                        name=lowered.symbol.name,
                        type_ref=self._copy_type(lowered.symbol.type_ref),
                        read_type=self._read_type(lowered.symbol.type_ref),
                        span=lowered.span,
                    ),
                    expr=lowered.initializer,
                    target_type=self._copy_type(lowered.symbol.type_ref),
                    span=lowered.span,
                ))
            if lowered.constructor_call is not None:
                initialization.append(HIRExpressionStatement(
                    expr=lowered.constructor_call, span=lowered.span
                ))
            return HIRSequence(
                body=[declaration, HIRBlock(body=initialization, span=statement.span)],
                span=statement.span,
            )
        return HIRBlock(body=[*prelude, lowered], span=statement.span)

    def _statement_inner(self, statement: Statement, scope: SemanticScope) -> HIRStatement:
        if type(statement) is VariableDeclaration:
            return self._variable_declaration(statement, scope, top_level=False)
        if type(statement) is Assignment:
            return self._assignment(statement, scope)
        if type(statement) is FunctionCall:
            value = self._expression(statement, scope)
            declaration = self.types.get(self._type_name(value.type_ref))
            if (not self._is_reference_type(value.type_ref)
                    and type(declaration) in {TypeDeclaration, EnumDeclaration}
                    and getattr(declaration, 'language_item', None) is None):
                self.expression_temporary_counter += 1
                symbol = HIRVariableSymbol(
                    name=f'$jack$expression$discarded${self.expression_temporary_counter}',
                    type_ref=self._copy_type(value.type_ref), synthetic=True,
                    span=statement.span,
                )
                return HIRBlock(body=[HIRVariableDeclaration(
                    symbol=symbol, initializer=value, span=statement.span,
                )], span=statement.span)
            return HIRExpressionStatement(expr=value, span=statement.span)
        if type(statement) is Return:
            expr = None if statement.expr is None else self._expression_for_target(
                statement.expr, self.lowering_return_type, scope
            )
            if (
                expr is not None
                and type(statement.expr) is VariableExpression
                and '.' not in statement.expr.name
                and expr.type_ref.borrow is None
            ):
                expr = HIRMoveExpression(
                    expr=expr,
                    type_ref=self._copy_type(expr.type_ref),
                    read_type=self._copy_type(expr.read_type or expr.type_ref),
                    span=statement.expr.span,
                )
            return HIRReturn(
                expr=expr,
                span=statement.span,
            )
        if type(statement) is Raise:
            expr = self._expression(statement.expr, scope)
            return HIRRaise(
                expr=expr,
                error_type=self._copy_type(expr.read_type or expr.type_ref),
                span=statement.span,
            )
        if type(statement) is Rethrow:
            return HIRRethrow(span=statement.span)
        if type(statement) is Print:
            if statement.expr is None:
                expr = self._name_expression(statement.name, scope, statement.span)
                return HIRPrint(expr=expr, label=statement.name, span=statement.span)
            return HIRPrint(
                expr=self._expression(statement.expr, scope),
                label=statement.name,
                span=statement.span,
            )
        if type(statement) is If:
            return self._if_statement(statement, scope)
        if type(statement) is Match:
            return self._match(statement, scope)
        if type(statement) is While:
            condition, condition_setup = self._loop_condition(
                statement.condition, scope
            )
            return HIRWhile(
                condition=condition,
                condition_setup=condition_setup,
                body=self._block(statement.body, SemanticScope(scope)),
                span=statement.span,
            )
        if type(statement) is For:
            return self._for_statement(statement, scope)
        if type(statement) is Try:
            return self._try_statement(statement, scope)
        if type(statement) is Defer:
            return HIRDefer(
                body=self._block(statement.body, SemanticScope(scope)),
                on_error=statement.on_error,
                span=statement.span,
            )
        if type(statement) is Block:
            return HIRBlock(
                body=self._block(statement.body, SemanticScope(scope)), span=statement.span
            )
        if type(statement) is UnsafeBlock:
            self.unsafe_depth += 1
            try:
                return HIRUnsafeBlock(
                    body=self._block(statement.body, SemanticScope(scope)),
                    span=statement.span,
                )
            finally:
                self.unsafe_depth -= 1
        raise HIRLoweringError(
            f'Statement "{type(statement).__name__}" cannot be lowered to HIR.',
            getattr(statement, 'span', None),
        )

    def _variable_declaration(
        self, declaration: VariableDeclaration, scope: SemanticScope, top_level: bool
    ) -> HIRVariableDeclaration:
        if declaration.expr is None:
            initializer = None
        elif declaration.constant and type(declaration.expr) is LiteralExpression:
            initializer = HIRLiteralExpression(
                value=copy.deepcopy(declaration.expr.value),
                literal_type=self._type_name(declaration.type),
                type_ref=self._copy_type(declaration.type),
                read_type=self._read_type(declaration.type),
                span=declaration.expr.span,
            )
        else:
            initializer = self._maybe_custom_copy(
                self._expression_for_target(declaration.expr, declaration.type, scope),
                declaration.type,
                declaration.expr,
            )
        symbol = self._symbol(declaration)
        if not top_level:
            symbol = replace(
                symbol,
                name=self._local_hir_name(declaration.name, scope),
                source_name=declaration.source_name or declaration.name,
            )
            scope.declare(
                declaration.name,
                SymbolInfo(
                    'variable',
                    declaration.type,
                    module_name=declaration.module_name or self.current_module_name,
                    public=declaration.public,
                    source_name=declaration.source_name or declaration.name,
                    can_return_borrow=False,
                    owned_local=declaration.type.borrow is None,
                    hir_name=symbol.name,
                ),
            )
        constructor_call = None
        if declaration.constructor_args is not None:
            constructor_call = self._call_expression(
                FunctionCall(
                    f'{declaration.name}.init',
                    declaration.constructor_args,
                    span=declaration.span,
                ),
                scope,
                record_source=False,
            )
        return HIRVariableDeclaration(
            symbol=symbol,
            initializer=initializer,
            constructor_call=constructor_call,
            initialized=initializer is not None or constructor_call is not None,
            span=declaration.span,
        )

    def _assignment(
        self, assignment: Assignment, scope: SemanticScope
    ) -> HIRAssignment:
        target = self._assignment_target(assignment.name, scope, assignment.span)
        return HIRAssignment(
            target=target,
            expr=self._maybe_custom_copy(
                self._expression_for_target(assignment.expr, target.type_ref, scope),
                target.type_ref,
                assignment.expr,
            ),
            target_type=self._copy_type(target.type_ref),
            span=assignment.span,
        )

    def _assignment_target(
        self, target: str | Expression, scope: SemanticScope, span: SourceSpan | None
    ) -> HIRExpression:
        if type(target) is str:
            expression = self._name_expression(target, scope, span)
            if (
                expression.type_ref.borrow is not None
                and not expression.type_ref.is_slice
            ):
                value_type = replace(expression.type_ref, borrow=None)
                return HIRDereferenceExpression(
                    expr=expression,
                    type_ref=value_type,
                    read_type=self._read_type(value_type),
                    span=span,
                )
            return expression
        return self._expression(target, scope)

    def _if_statement(self, statement: If, scope: SemanticScope) -> HIRStatement:
        lowered_branches = [
            (
                branch,
                *self._expression_with_isolated_prelude(branch.condition, scope),
                self._block(branch.body, SemanticScope(scope)),
            )
            for branch in statement.branches
        ]
        fallback = (
            None if statement.else_body is None
            else self._block(statement.else_body, SemanticScope(scope))
        )
        if not any(prelude for _, _, prelude, _ in lowered_branches):
            return HIRIf(
                branches=[HIRIfBranch(
                    condition=condition, body=body, span=branch.span
                ) for branch, condition, _, body in lowered_branches],
                else_body=fallback,
                span=statement.span,
            )
        for branch, condition, prelude, body in reversed(lowered_branches):
            if prelude:
                self.expression_temporary_counter += 1
                name = f'$jack$expression$condition${self.expression_temporary_counter}'
                condition_type = TypeReference('bool')
                declaration = HIRVariableDeclaration(
                    symbol=HIRVariableSymbol(
                        name=name, type_ref=condition_type, synthetic=True,
                        span=branch.condition.span,
                    ),
                    initialized=False,
                    span=branch.condition.span,
                )
                evaluation = HIRBlock(body=[
                    *prelude,
                    HIRAssignment(
                        target=HIRVariableExpression(
                            name=name, type_ref=condition_type,
                            read_type=condition_type, span=branch.condition.span,
                        ),
                        expr=condition,
                        target_type=condition_type,
                        span=branch.condition.span,
                    ),
                ], span=branch.condition.span)
                condition = HIRVariableExpression(
                    name=name, type_ref=condition_type,
                    read_type=condition_type, span=branch.condition.span,
                )
                current: HIRStatement = HIRSequence(body=[
                    declaration,
                    evaluation,
                    HIRIf(
                        branches=[HIRIfBranch(
                            condition=condition, body=body, span=branch.span
                        )],
                        else_body=fallback,
                        span=branch.span,
                    ),
                ], span=branch.span)
            else:
                current = HIRIf(
                    branches=[HIRIfBranch(
                        condition=condition, body=body, span=branch.span
                    )],
                    else_body=fallback,
                    span=branch.span,
                )
            fallback = [current]
        assert fallback is not None and len(fallback) == 1
        return fallback[0]

    def _expression_with_isolated_prelude(
        self, expression: Expression, scope: SemanticScope
    ) -> tuple[HIRExpression, list[HIRStatement]]:
        self.expression_preludes.append([])
        try:
            lowered = self._expression(expression, scope)
            prelude = self.expression_preludes[-1]
        finally:
            self.expression_preludes.pop()
        return lowered, prelude

    def _loop_condition(
        self, expression: Expression, scope: SemanticScope
    ) -> tuple[HIRExpression, list[HIRStatement]]:
        condition, prelude = self._expression_with_isolated_prelude(expression, scope)
        if not prelude:
            return condition, []
        self.expression_temporary_counter += 1
        name = f'$jack$expression$loop$condition${self.expression_temporary_counter}'
        condition_type = TypeReference('bool')
        assignment = HIRAssignment(
            target=HIRVariableExpression(
                name=name, type_ref=condition_type, read_type=condition_type,
                span=expression.span,
            ),
            expr=condition,
            target_type=condition_type,
            span=expression.span,
        )
        # The condition slot is declared by its setup on each evaluation. It is
        # scalar and remains valid after the nested temporary scope is cleaned.
        setup = [
            HIRVariableDeclaration(
                symbol=HIRVariableSymbol(
                    name=name, type_ref=condition_type, synthetic=True,
                    span=expression.span,
                ),
                initialized=False,
                span=expression.span,
            ),
            HIRBlock(body=[*prelude, assignment], span=expression.span),
        ]
        return HIRVariableExpression(
            name=name, type_ref=condition_type, read_type=condition_type,
            span=expression.span,
        ), setup

    def _match(self, statement: Match, scope: SemanticScope) -> HIRExpression:
        scrutinee = self._expression(statement.scrutinee, scope)
        enum_name = self._type_name(self._element_type(scrutinee.type_ref))
        declaration = self.types[enum_name]
        ownership = scrutinee.type_ref.borrow or 'move'
        if scrutinee.type_ref.borrow is not None:
            # Matching an existing borrow needs its address, not a payload copy.
            scrutinee = replace(scrutinee, read_type=None)
        arms: list[HIRMatchArm] = []
        expression_preludes: list[list[HIRStatement]] = []
        variants = {variant.name: (index, variant) for index, variant in enumerate(declaration.variants)}
        for arm in statement.arms:
            arm_scope = SemanticScope(scope)
            bindings: list[HIRMatchBinding] = []
            discriminant = None
            if arm.variant_name is not None:
                discriminant, variant = variants[arm.variant_name]
                for field_index, (binding, parameter) in enumerate(zip(arm.bindings, variant.parameters)):
                    symbol = None
                    binding_name = binding.name
                    synthetic = False
                    if binding_name is None and ownership == 'move':
                        self.match_temporary_counter += 1
                        binding_name = f'$jack$match$ignored${self.match_temporary_counter}'
                        synthetic = True
                    if binding_name is not None:
                        binding_type = self._copy_type(parameter.type)
                        if ownership in {'in', 'out', 'inout'}:
                            binding_type.borrow = ownership
                        source_binding_name = binding_name
                        binding_name = self._local_hir_name(binding_name, arm_scope)
                        symbol = HIRVariableSymbol(
                            name=binding_name,
                            source_name=source_binding_name,
                            type_ref=binding_type,
                            synthetic=synthetic,
                            passing_mode=parameter.passing_mode,
                            span=binding.span,
                        )
                        arm_scope.declare(
                            source_binding_name,
                            SymbolInfo(
                                'variable', binding_type,
                                owned_local=ownership == 'move',
                                passing_mode=parameter.passing_mode,
                                hir_name=binding_name,
                            ),
                        )
                    bindings.append(HIRMatchBinding(
                        symbol=symbol,
                        field_index=field_index,
                        span=binding.span,
                    ))
            arm_expression = None
            arm_prelude: list[HIRStatement] = []
            if arm.expr is not None:
                arm_expression, arm_prelude = self._expression_with_isolated_prelude(
                    arm.expr, arm_scope
                )
            expression_preludes.append(arm_prelude)
            arms.append(HIRMatchArm(
                variant_name=arm.variant_name,
                discriminant=discriminant,
                bindings=bindings,
                body=None if arm.body is None else self._block(arm.body, arm_scope),
                expression=arm_expression,
                span=arm.span,
            ))
        # Arms were validated before lowering. Revalidating statement arms here
        # would run returns outside their semantic function context.
        result_type = (
            arms[0].expression.read_type
            if arms and arms[0].expression is not None
            else TypeReference('void')
        )
        lowered_match = HIRMatch(
            scrutinee=scrutinee,
            ownership=ownership,
            arms=arms,
            type_ref=self._copy_type(result_type),
            read_type=self._read_type(result_type),
            span=statement.span,
        )
        if arms and arms[0].expression is not None and any(expression_preludes):
            if not self.expression_preludes:
                raise HIRLoweringError(
                    'Match temporary is not inside a full expression.', statement.span
                )
            self.expression_temporary_counter += 1
            name = f'$jack$expression$match${self.expression_temporary_counter}'
            result_symbol = HIRVariableSymbol(
                name=name, type_ref=self._copy_type(result_type), synthetic=True,
                span=statement.span,
            )
            result = HIRVariableExpression(
                name=name, type_ref=self._copy_type(result_type),
                read_type=self._read_type(result_type), span=statement.span,
            )
            self.expression_preludes[-1].append(HIRVariableDeclaration(
                symbol=result_symbol, initialized=False, span=statement.span
            ))
            statement_arms = []
            for arm, prelude in zip(arms, expression_preludes):
                assert arm.expression is not None
                statement_arms.append(replace(
                    arm,
                    expression=None,
                    body=[*prelude, HIRAssignment(
                        target=result,
                        expr=arm.expression,
                        target_type=self._copy_type(result_type),
                        span=arm.span,
                    )],
                ))
            self.expression_preludes[-1].append(replace(
                lowered_match,
                arms=statement_arms,
                type_ref=TypeReference('void'),
                read_type=TypeReference('void'),
            ))
            return result
        return lowered_match

    def _for_statement(self, statement: For, scope: SemanticScope) -> HIRFor:
        loop_scope = SemanticScope(scope)
        initializer = (
            None
            if statement.initializer is None
            else self._record_statement(
                statement.initializer,
                self._statement(statement.initializer, loop_scope),
            )
        )
        condition = None
        condition_setup: list[HIRStatement] = []
        if statement.condition is not None:
            condition, condition_setup = self._loop_condition(
                statement.condition, loop_scope
            )
        return HIRFor(
            initializer=initializer,
            condition=condition,
            condition_setup=condition_setup,
            update=(
                None
                if statement.update is None
                else self._record_statement(
                    statement.update,
                    self._statement(statement.update, loop_scope),
                )
            ),
            body=self._block(statement.body, SemanticScope(loop_scope)),
            span=statement.span,
        )

    def _try_statement(self, statement: Try, scope: SemanticScope) -> HIRTry:
        catches: list[HIRCatchClause] = []
        for catch in statement.catches:
            catch_scope = SemanticScope(scope)
            catch_name = None
            if catch.name is not None:
                catch_name = self._local_hir_name(catch.name, catch_scope)
                catch_scope.declare(
                    catch.name,
                    SymbolInfo(
                        'variable',
                        catch.error_type,
                        module_name=self.current_module_name,
                        hir_name=catch_name,
                    ),
                )
            catches.append(
                HIRCatchClause(
                    error_type=self._copy_type(catch.error_type),
                    name=catch_name,
                    body=self._block(catch.body, catch_scope),
                    span=catch.span,
                )
            )
        return HIRTry(
            body=self._block(statement.body, SemanticScope(scope)),
            catches=catches,
            span=statement.span,
        )

    def _record_expression(
        self, source: Expression, expression: HIRExpression
    ) -> HIRExpression:
        return expression

    def _expression(self, expression: Expression, scope: SemanticScope) -> HIRExpression:
        if type(expression) is LiteralExpression:
            literal_type = self.literal_types.get(id(expression), expression.type)
            type_ref = TypeReference(literal_type)
            return self._record_expression(
                expression,
                HIRLiteralExpression(
                    value=expression.value,
                    literal_type=literal_type,
                    type_ref=type_ref,
                    read_type=self._read_type(type_ref),
                    span=expression.span,
                ),
            )
        if isinstance(expression, MemberExpression):
            target = self._expression(expression.target, scope)
            target = self._materialize_receiver(target, expression.target)
            field_type = self._member_type(target.type_ref, expression.member)
            return self._record_expression(expression, HIRFieldAccessExpression(
                target=target, field_name=expression.member,
                owner_type_name=self._type_name(self._element_type(target.type_ref)),
                from_view=self._view_field_for_type(target.type_ref, expression.member) is not None,
                type_ref=self._copy_type(field_type), read_type=self._read_type(field_type),
                span=expression.span,
            ))
        if type(expression) is VariableExpression:
            enum_type = self._fieldless_enum_value_type(expression)
            if enum_type is not None:
                enum_name, variant_name = expression.name.rsplit('.', 1)
                declaration = self.types[enum_name]
                discriminant = next(
                    index for index, variant in enumerate(declaration.variants)
                    if variant.name == variant_name
                )
                return self._record_expression(
                    expression,
                    HIREnumConstructExpression(
                        enum_name=enum_name,
                        variant_name=variant_name,
                        discriminant=discriminant,
                        arguments=[],
                        type_ref=self._copy_type(enum_type),
                        read_type=self._read_type(enum_type),
                        span=expression.span,
                    ),
                )
            return self._name_expression(
                expression.name,
                scope,
                expression.span,
                source=expression,
            )
        if type(expression) is FunctionCall:
            enum_construct = self._enum_constructor(expression, scope)
            if enum_construct is not None:
                return self._record_expression(expression, enum_construct)
            if (isinstance(expression.callee, MemberExpression)
                    and expression.callee.member in {'write', 'take', 'borrow', 'borrow_mut'}):
                receiver_type = self._expression_type(expression.callee.target, scope, check_reads=False)
                declaration = self.types.get(self._type_name(self._element_type(receiver_type)))
                if receiver_type.pointer_mode is None and declaration is not None and getattr(declaration, 'language_item', None) == 'MaybeUninit':
                    return self._maybe_uninit_expression(expression, scope, declaration)
            if not expression.function_name:
                if isinstance(expression.callee, MemberExpression):
                    receiver_type = self._expression_type(
                        expression.callee.target, scope, check_reads=False
                    )
                    if receiver_type.pointer_mode is not None:
                        pointer = self._expression(expression.callee.target, scope)
                        if expression.callee.member == 'offset':
                            return self._record_expression(
                                expression,
                                HIRPointerOffsetExpression(
                                    pointer=pointer,
                                    offset=self._expression(expression.parameters[0], scope),
                                    type_ref=self._copy_type(receiver_type),
                                    read_type=self._copy_type(receiver_type),
                                    span=expression.span,
                                ),
                            )
                        if expression.callee.member == 'cast':
                            target = expression.parameters[0]
                            assert type(target) is TypeExpression
                            type_ref = self._copy_type(target.type_ref)
                            type_ref.pointer_mode = receiver_type.pointer_mode
                            type_ref.nullable = receiver_type.nullable
                            return self._record_expression(
                                expression,
                                HIRPointerCastExpression(
                                    pointer=pointer,
                                    type_ref=type_ref,
                                    read_type=self._copy_type(type_ref),
                                    span=expression.span,
                                ),
                            )
                return self._call_expression(expression, scope)
            if expression.function_name == 'raw':
                argument = expression.parameters[0]
                assert type(argument) is BorrowExpression
                inner = self._expression(argument.expr, scope)
                type_ref = TypeReference(
                    inner.type_ref.name,
                    copy.deepcopy(inner.type_ref.arguments),
                    pointer_mode=(
                        'inout' if argument.mode in {'out', 'inout'} else 'in'
                    ),
                )
                return self._record_expression(
                    expression,
                    HIRRawAddressExpression(
                        mode=argument.mode,
                        expr=inner,
                        type_ref=type_ref,
                        read_type=self._copy_type(type_ref),
                        span=expression.span,
                    ),
                )
            if expression.function_name == 'initialized_slice':
                pointer = self._expression(expression.parameters[0], scope)
                length = self._expression(expression.parameters[1], scope)
                type_ref = TypeReference(
                    pointer.type_ref.name,
                    copy.deepcopy(pointer.type_ref.arguments),
                    is_slice=True,
                    borrow='in',
                )
                return self._record_expression(
                    expression,
                    HIRInitializedSliceExpression(
                        pointer=pointer,
                        length=length,
                        type_ref=type_ref,
                        read_type=self._copy_type(type_ref),
                        span=expression.span,
                    ),
                )
            if expression.function_name.endswith('.offset'):
                receiver_name = expression.function_name.rsplit('.', 1)[0]
                pointer = self._name_expression(receiver_name, scope, expression.span)
                return self._record_expression(
                    expression,
                    HIRPointerOffsetExpression(
                        pointer=pointer,
                        offset=self._expression(expression.parameters[0], scope),
                        type_ref=self._copy_type(pointer.type_ref),
                        read_type=self._copy_type(pointer.type_ref),
                        span=expression.span,
                    ),
                )
            if expression.function_name.endswith('.cast'):
                receiver_name = expression.function_name.rsplit('.', 1)[0]
                pointer = self._name_expression(receiver_name, scope, expression.span)
                target = expression.parameters[0]
                assert type(target) is TypeExpression
                type_ref = self._copy_type(target.type_ref)
                type_ref.pointer_mode = pointer.type_ref.pointer_mode
                type_ref.nullable = pointer.type_ref.nullable
                return self._record_expression(
                    expression,
                    HIRPointerCastExpression(
                        pointer=pointer,
                        type_ref=type_ref,
                        read_type=self._copy_type(type_ref),
                        span=expression.span,
                    ),
                )
            return self._call_expression(expression, scope)
        if type(expression) is FormattedStringExpression:
            return self._record_expression(
                expression,
                HIRFormattedStringExpression(
                    parts=[
                        part if type(part) is str else self._expression(part, scope)
                        for part in expression.parts
                    ],
                    type_ref=TypeReference('str'),
                    read_type=TypeReference('str'),
                    span=expression.span,
                ),
            )
        if type(expression) is StructLiteralExpression:
            type_ref = self._copy_type(expression.type_ref)
            return self._record_expression(
                expression,
                HIRStructLiteralExpression(
                    fields=self._struct_literal_fields(expression, scope),
                    type_ref=type_ref,
                    read_type=self._read_type(type_ref),
                    span=expression.span,
                ),
            )
        if type(expression) is EnumVariantExpression:
            return self._record_expression(
                expression,
                self._enum_variant_construct(
                    expression.type_ref,
                    expression.variant_name,
                    expression.arguments or [],
                    scope,
                    expression.span,
                ),
            )
        if type(expression) is Match:
            return self._record_expression(expression, self._match(expression, scope))
        if type(expression) is UnaryExpression:
            inner = self._expression(expression.expr, scope)
            type_ref = self._copy_type(inner.read_type or inner.type_ref)
            return self._record_expression(
                expression,
                HIRUnaryExpression(
                    operator=expression.operator,
                    expr=inner,
                    type_ref=type_ref,
                    read_type=self._read_type(type_ref),
                    span=expression.span,
                ),
            )
        if type(expression) is CompositeExpression:
            left = self._expression(expression.left, scope)
            left = self._stage_effectful_operand(left, None, expression.left)
            if expression.operator in {'&&', '||'}:
                right, right_prelude = self._expression_with_isolated_prelude(
                    expression.right, scope
                )
                if right_prelude:
                    self.expression_temporary_counter += 1
                    name = f'$jack$expression$lazy${self.expression_temporary_counter}'
                    result_type = TypeReference('bool')
                    result = HIRVariableExpression(
                        name=name, type_ref=result_type, read_type=result_type,
                        span=expression.span,
                    )
                    self.expression_preludes[-1].append(HIRVariableDeclaration(
                        symbol=HIRVariableSymbol(
                            name=name, type_ref=result_type, synthetic=True,
                            span=expression.span,
                        ),
                        initialized=False,
                        span=expression.span,
                    ))
                    selected = HIRBlock(body=[
                        *right_prelude,
                        HIRAssignment(
                            target=result, expr=right,
                            target_type=result_type, span=expression.right.span,
                        ),
                    ], span=expression.right.span)
                    default = HIRAssignment(
                        target=result,
                        expr=HIRLiteralExpression(
                            value=expression.operator == '||',
                            literal_type='bool', type_ref=result_type,
                            read_type=result_type, span=expression.span,
                        ),
                        target_type=result_type,
                        span=expression.span,
                    )
                    branch = HIRIf(
                        branches=[HIRIfBranch(
                            condition=left,
                            body=([selected] if expression.operator == '&&' else [default]),
                            span=expression.span,
                        )],
                        else_body=([default] if expression.operator == '&&' else [selected]),
                        span=expression.span,
                    )
                    self.expression_preludes[-1].append(branch)
                    return self._record_expression(expression, result)
            else:
                right = self._expression(expression.right, scope)
                right = self._stage_effectful_operand(right, None, expression.right)
            type_ref = self._composite_result_type(left, expression.operator)
            return self._record_expression(
                expression,
                HIRCompositeExpression(
                    left=left,
                    operator=expression.operator,
                    right=right,
                    type_ref=type_ref,
                    read_type=self._read_type(type_ref),
                    span=expression.span,
                ),
            )
        if type(expression) is IndexExpression:
            target = self._expression(expression.target, scope)
            target = self._materialize_receiver(target, expression.target)
            index = self._expression(expression.index, scope)
            type_ref = self._indexed_element_type(target.type_ref)
            return self._record_expression(
                expression,
                HIRIndexExpression(
                    target=target,
                    index=index,
                    type_ref=type_ref,
                    read_type=self._read_type(type_ref),
                    span=expression.span,
                ),
            )
        if type(expression) is SliceExpression:
            target = self._expression(expression.target, scope)
            target = self._materialize_receiver(target, expression.target)
            type_ref = TypeReference(self._element_type(target.type_ref).name, is_slice=True)
            return self._record_expression(
                expression,
                HIRSliceExpression(
                    target=target,
                    start=None if expression.start is None else self._expression(expression.start, scope),
                    end=None if expression.end is None else self._expression(expression.end, scope),
                    type_ref=type_ref,
                    read_type=self._read_type(type_ref),
                    span=expression.span,
                ),
            )
        if type(expression) is BorrowExpression:
            inner = self._expression(expression.expr, scope)
            type_ref = self._borrow_type(inner.type_ref, expression.mode)
            return self._record_expression(
                expression,
                HIRBorrowExpression(
                    mode=expression.mode,
                    expr=inner,
                    type_ref=type_ref,
                    read_type=self._read_type(type_ref),
                    span=expression.span,
                ),
            )
        if type(expression) is MoveExpression:
            inner = self._expression(expression.expr, scope)
            return self._record_expression(
                expression,
                HIRMoveExpression(
                    expr=inner,
                    type_ref=self._copy_type(inner.type_ref),
                    read_type=self._copy_type(inner.read_type or inner.type_ref),
                    span=expression.span,
                ),
            )
        if type(expression) is DereferenceExpression:
            inner = self._expression(expression.expr, scope)
            type_ref = self._element_type(inner.type_ref)
            return self._record_expression(
                expression,
                HIRDereferenceExpression(
                    expr=inner,
                    type_ref=type_ref,
                    read_type=self._copy_type(type_ref),
                    span=expression.span,
                ),
            )
        raise HIRLoweringError(
            f'Expression "{type(expression).__name__}" cannot be lowered to HIR.',
            getattr(expression, 'span', None),
        )

    def _enum_constructor(
        self, call: FunctionCall, scope: SemanticScope
    ) -> HIREnumConstructExpression | None:
        if '.' not in call.function_name:
            return None
        enum_name, variant_name = call.function_name.rsplit('.', 1)
        declaration = self.types.get(enum_name)
        if type(declaration) is not EnumDeclaration:
            return None
        return self._enum_variant_construct(
            TypeReference(enum_name), variant_name, call.parameters, scope, call.span
        )

    def _enum_variant_construct(
        self,
        type_ref: TypeReference,
        variant_name: str,
        arguments: list[Expression],
        scope: SemanticScope,
        span: SourceSpan | None,
    ) -> HIREnumConstructExpression:
        enum_name = self._type_name(type_ref)
        declaration = self.types[enum_name]
        discriminant, variant = next(
            (index, candidate)
            for index, candidate in enumerate(declaration.variants)
            if candidate.name == variant_name
        )
        lowered: list[HIRExpression] = []
        for argument, parameter in zip(arguments, variant.parameters):
            value = self._expression_for_target(argument, parameter.type, scope)
            if parameter.passing_mode == 'move':
                value = HIRMoveExpression(
                    expr=value,
                    type_ref=self._copy_type(value.type_ref),
                    read_type=self._copy_type(value.read_type or value.type_ref),
                    span=argument.span,
                )
            else:
                value = self._maybe_custom_copy(value, parameter.type, argument)
            lowered.append(self._stage_effectful_operand(value, parameter.type, argument))
        result_type = self._copy_type(type_ref)
        return HIREnumConstructExpression(
            enum_name=enum_name,
            variant_name=variant_name,
            discriminant=discriminant,
            arguments=lowered,
            type_ref=result_type,
            read_type=self._read_type(result_type),
            span=span,
        )

    def _expression_for_target(
        self, expression: Expression, target_type: TypeReference, scope: SemanticScope
    ) -> HIRExpression:
        """Lower a value whose type may come from the slot it initializes."""
        if type(expression) is ArrayLiteralExpression:
            return self._array_literal(expression, target_type, scope)
        if type(expression) is ArrayRepeatExpression:
            return self._array_repeat(expression, target_type, scope)
        return self._expression(expression, scope)

    def _array_literal(
        self, expression: ArrayLiteralExpression, target_type: TypeReference, scope: SemanticScope
    ) -> HIRArrayLiteralExpression:
        element_type = self._element_type(target_type)
        array_type = self._copy_type(target_type)
        return HIRArrayLiteralExpression(
            elements=[
                self._stage_effectful_operand(
                    self._maybe_custom_copy(
                        self._expression_for_target(element, element_type, scope),
                        element_type,
                        element,
                    ),
                    element_type,
                    element,
                )
                for element in expression.elements
            ],
            type_ref=array_type,
            read_type=self._read_type(array_type),
            span=expression.span,
        )

    def _array_repeat(
        self, expression: ArrayRepeatExpression, target_type: TypeReference, scope: SemanticScope
    ) -> HIRExpression:
        element_type = self._element_type(target_type)
        array_type = self._copy_type(target_type)
        count = int(expression.count.value)
        value = self._maybe_custom_copy(
            self._expression_for_target(expression.value, element_type, scope),
            element_type,
            expression.value,
        )
        if self._type_name(element_type) not in self.copy_helper_names:
            return HIRArrayRepeatExpression(
                value=self._stage_effectful_operand(value, element_type, expression.value),
                count=count,
                type_ref=array_type,
                read_type=self._read_type(array_type),
                span=expression.span,
            )
        # A custom copy runs per element, from a local that scope cleanup owns.
        self.expression_temporary_counter += 1
        name = f'$jack$expression$repeat${self.expression_temporary_counter}'
        self.expression_preludes[-1].append(HIRVariableDeclaration(
            symbol=HIRVariableSymbol(
                name=name, type_ref=self._copy_type(element_type), synthetic=True,
                span=expression.span,
            ),
            initializer=value,
            span=expression.span,
        ))
        source = HIRVariableExpression(
            name=name, type_ref=self._copy_type(element_type),
            read_type=self._read_type(element_type), span=expression.span,
        )
        return HIRArrayLiteralExpression(
            elements=[
                self._maybe_custom_copy(source, element_type, expression)
                for _ in range(count)
            ],
            type_ref=array_type,
            read_type=self._read_type(array_type),
            span=expression.span,
        )

    def _struct_literal_fields(
        self, expression: StructLiteralExpression, scope: SemanticScope
    ) -> list[HIRStructLiteralField]:
        declaration = self._type_declaration_for(expression.type_ref)
        field_types = {field.name: field.type for field in declaration.fields}
        return [
            HIRStructLiteralField(
                name=field.name,
                expr=self._stage_effectful_operand(
                    self._maybe_custom_copy(
                        self._expression_for_target(field.expr, field_types[field.name], scope),
                        field_types[field.name],
                        field.expr,
                    ),
                    field_types[field.name],
                    field.expr,
                ),
                span=field.span,
            )
            for field in expression.fields
        ]

    def _name_expression(
        self,
        name: str,
        scope: SemanticScope,
        span: SourceSpan | None,
        source: Expression | None = None,
    ) -> HIRExpression:
        parts = name.split('.')
        if any(part == '' for part in parts):
            raise HIRLoweringError(f'Invalid name "{name}".', span)
        info = scope.get(parts[0])
        if info is None or info.kind != 'variable' or info.type_ref is None:
            raise HIRLoweringError(f'Unknown value "{parts[0]}" while lowering HIR.', span)

        current_type = info.type_ref
        expr: HIRExpression = HIRVariableExpression(
            name=info.hir_name or parts[0],
            type_ref=self._copy_type(current_type),
            read_type=self._read_type(current_type),
            span=span,
        )

        for field_name in parts[1:]:
            view_field = self._view_field_for_type(current_type, field_name)
            if view_field is not None:
                current_type = view_field.type
                expr = HIRFieldAccessExpression(
                    target=expr,
                    field_name=field_name,
                    owner_type_name=self._type_name(self._element_type(expr.type_ref)),
                    from_view=True,
                    type_ref=self._copy_type(current_type),
                    read_type=self._read_type(current_type),
                    span=span,
                )
                continue

            type_decl = self._type_declaration_for(current_type)
            field = next((field for field in type_decl.fields if field.name == field_name), None)
            if field is None:
                raise HIRLoweringError(
                    f'Type "{type_decl.name}" has no field "{field_name}" while lowering HIR.',
                    span,
                )
            current_type = field.type
            expr = HIRFieldAccessExpression(
                target=expr,
                field_name=field_name,
                owner_type_name=type_decl.name,
                from_view=False,
                type_ref=self._copy_type(current_type),
                read_type=self._read_type(current_type),
                span=span,
            )

        if source is not None:
            return self._record_expression(source, expr)
        return expr

    def _maybe_uninit_expression(self, expression, scope, declaration):
        receiver = self._expression(expression.callee.target, scope)
        method_name = expression.callee.member
        assert declaration.language_item_type is not None
        element = self._copy_type(declaration.language_item_type)
        if method_name == 'write':
            value = self._expression(expression.parameters[0], scope)
            if isinstance(value, HIRVariableExpression):
                value = HIRMoveExpression(
                    expr=value, type_ref=self._copy_type(value.type_ref),
                    read_type=self._copy_type(value.read_type),
                    span=expression.parameters[0].span,
                )
            return HIRMaybeUninitWriteExpression(
                slot=receiver, value=value, type_ref=TypeReference('void'),
                read_type=TypeReference('void'), span=expression.span,
            )
        if method_name == 'take':
            return HIRMaybeUninitTakeExpression(
                slot=receiver, type_ref=element, read_type=self._copy_type(element),
                span=expression.span,
            )
        mode = 'in' if method_name == 'borrow' else 'inout'
        borrowed = self._copy_type(element)
        borrowed.borrow = mode
        return HIRMaybeUninitBorrowExpression(
            slot=receiver, mode=mode, type_ref=borrowed,
            read_type=self._copy_type(borrowed), span=expression.span,
        )

    def _call_expression(
        self, call: FunctionCall, scope: SemanticScope, *, record_source: bool = True
    ) -> HIRCallExpression:
        target, receiver, implicit_self = self._call_target(call, scope)
        arguments = []
        for index, argument in enumerate(call.parameters):
            parameter = target.parameters[index] if index < len(target.parameters) else None
            lowered = (
                self._expression(argument, scope)
                if parameter is None
                else self._expression_for_target(argument, parameter.type_ref, scope)
            )
            if index < len(target.parameters):
                assert parameter is not None
                if (
                    parameter.type_ref.borrow is not None
                    and (
                        lowered.type_ref.borrow is None
                        or (
                            lowered.type_ref.is_slice
                            and lowered.type_ref.borrow != parameter.type_ref.borrow
                        )
                    )
                ):
                    lowered = HIRBorrowExpression(
                        mode=parameter.type_ref.borrow,
                        expr=self._materialize_receiver(lowered, argument),
                        type_ref=self._copy_type(parameter.type_ref),
                        read_type=self._read_type(parameter.type_ref),
                        span=argument.span,
                    )
                elif parameter.passing_mode == 'move':
                    lowered = HIRMoveExpression(
                        expr=lowered,
                        type_ref=self._copy_type(lowered.type_ref),
                        read_type=self._copy_type(lowered.read_type or lowered.type_ref),
                        span=argument.span,
                    )
                elif parameter.type_ref.borrow is None:
                    lowered = self._maybe_custom_copy(
                        lowered, parameter.type_ref, argument
                    )
            arguments.append(
                self._stage_effectful_operand(
                    lowered, parameter.type_ref if parameter is not None else None, argument
                )
            )
        expression = HIRCallExpression(
            target=target,
            arguments=arguments,
            receiver=receiver,
            implicit_self_argument=implicit_self,
            type_ref=self._copy_type(target.return_type),
            read_type=self._read_type(target.return_type),
            span=call.span,
        )
        if record_source:
            return self._record_expression(call, expression)
        return expression

    def _maybe_custom_copy(
        self,
        expression: HIRExpression,
        target_type: TypeReference,
        source: Expression,
    ) -> HIRExpression:
        if type(source) is MoveExpression or target_type.borrow is not None:
            return expression
        # Only a place keeps its value; any other expression is already a fresh one.
        if not isinstance(expression, (
            HIRVariableExpression, HIRFieldAccessExpression,
            HIRIndexExpression, HIRDereferenceExpression,
        )):
            return expression
        normalized_target = self._copy_type(target_type)
        type_name = self._type_name(normalized_target)
        helper_name = self.copy_helper_names.get(type_name)
        if helper_name is None:
            return expression
        helper = self.functions.get(helper_name)
        if helper is None:
            return expression
        borrow_type = normalized_target
        borrow_type.borrow = 'in'
        borrowed = HIRBorrowExpression(
            mode='in',
            expr=expression,
            type_ref=self._copy_type(borrow_type),
            read_type=self._read_type(borrow_type),
            span=source.span,
        )
        call = HIRCallExpression(
            target=HIRCallTarget(
                kind='function',
                name=helper_name,
                return_type=self._copy_type(helper.return_type),
                parameters=[self._symbol(parameter) for parameter in helper.parameters],
                raises=self._copy_types(helper.raises),
                owner_type_name=None,
            ),
            arguments=[borrowed],
            type_ref=self._copy_type(helper.return_type),
            read_type=self._read_type(helper.return_type),
            span=source.span,
        )
        wrapper_name = self.copy_helper_results.get(type_name)
        if wrapper_name is None:
            return call
        return HIRFieldAccessExpression(
            target=call,
            field_name='value',
            owner_type_name=wrapper_name,
            from_view=False,
            type_ref=self._copy_type(target_type),
            read_type=self._read_type(target_type),
            span=source.span,
        )

    def _call_target(
        self, call: FunctionCall, scope: SemanticScope
    ) -> tuple[HIRCallTarget, HIRExpression | None, HIRBorrowExpression | None]:
        if not call.function_name:
            return self._method_call_target(call, scope)
        if call.function_name in {'sizeof', 'alignof'}:
            raise HIRLoweringError(
                f'{call.function_name} must be folded by the compile-time pass.',
                call.span,
            )
        if '.' in call.function_name:
            return self._method_call_target(call, scope)
        if call.function_name == 'len':
            return (
                HIRCallTarget(kind='len', name='len', return_type=TypeReference('usize')),
                None,
                None,
            )
        if is_builtin_type(call.function_name):
            return (
                HIRCallTarget(
                    kind='builtin_conversion',
                    name=call.function_name,
                    return_type=TypeReference(call.function_name),
                ),
                None,
                None,
            )

        declaration = self.functions.get(call.function_name)
        if declaration is None:
            raise HIRLoweringError(
                f'Unknown function "{call.function_name}" while lowering HIR.',
                call.span,
            )
        return (
            HIRCallTarget(
                kind='function',
                name=call.function_name,
                return_type=self._copy_type(declaration.return_type),
                parameters=[self._symbol(parameter) for parameter in declaration.parameters],
                raises=self._copy_types(declaration.raises),
                extern=declaration.extern,
                abi=declaration.abi,
            ),
            None,
            None,
        )

    def _method_call_target(
        self, call: FunctionCall, scope: SemanticScope
    ) -> tuple[HIRCallTarget, HIRExpression, HIRBorrowExpression]:
        if call.function_name:
            receiver_name, method_name = call.function_name.rsplit('.', 1)
            receiver = self._name_expression(receiver_name, scope, call.span)
        else:
            receiver_name = None
            method_name = call.callee.member
            receiver = self._expression(call.callee.target, scope)
            receiver = self._materialize_receiver(receiver, call.callee.target)
        type_decl = self._type_declaration_for(receiver.type_ref)
        method = self._visible_method_for_call(
            type_decl, method_name, call.interface_name
        )
        if method is None:
            raise HIRLoweringError(
                f'Type "{type_decl.name}" has no method "{method_name}" while lowering HIR.',
                call.span,
            )
        self_parameter = self._hir_method_self_parameter(type_decl, method)
        self_type = self._copy_type(self_parameter.type)
        implicit_self = HIRBorrowExpression(
            mode=self_type.borrow or 'inout',
            expr=receiver,
            type_ref=self_type,
            read_type=self._read_type(self_type),
            span=call.span,
        )
        return (
            HIRCallTarget(
                kind='method',
                name=f'{type_decl.name}.{method.name}',
                return_type=self._copy_type(method.return_type),
                parameters=[self._symbol(parameter) for parameter in method.parameters],
                self_parameter=self._symbol(self_parameter),
                raises=self._copy_types(method.raises),
                extern=method.extern,
                abi=method.abi,
                owner_type_name=type_decl.name,
                receiver_name=receiver_name,
            ),
            receiver,
            implicit_self,
        )

    def _materialize_receiver(
        self, receiver: HIRExpression, source: Expression
    ) -> HIRExpression:
        if not isinstance(receiver, (
            HIRCallExpression, HIRStructLiteralExpression,
            HIREnumConstructExpression, HIRMatch,
        )):
            return receiver
        if not self.expression_preludes:
            raise HIRLoweringError(
                'Owned temporary receiver is not inside a full expression.', source.span
            )
        self.expression_temporary_counter += 1
        name = f'$jack$expression$temp${self.expression_temporary_counter}'
        symbol = HIRVariableSymbol(
            name=name,
            type_ref=self._copy_type(receiver.type_ref),
            synthetic=True,
            span=source.span,
        )
        self.expression_preludes[-1].append(
            HIRVariableDeclaration(
                symbol=symbol,
                initializer=receiver,
                span=source.span,
            )
        )
        return HIRVariableExpression(
            name=name,
            type_ref=self._copy_type(receiver.type_ref),
            read_type=self._read_type(receiver.type_ref),
            span=source.span,
        )

    def _stage_effectful_operand(
        self,
        operand: HIRExpression,
        slot_type: TypeReference | None,
        source: Expression,
    ) -> HIRExpression:
        """Evaluate an effectful operand now, into a synthetic local.

        Operands of one expression run left to right, and a value already
        produced stays owned by its local, so scope cleanup destroys it if a
        later operand raises. `slot_type` is the declared type of the parameter,
        field or element receiving the operand, when it has one.
        """
        if not self._hir_expression_has_call(operand):
            return operand
        if not self.expression_preludes:
            return operand
        self.expression_temporary_counter += 1
        name = f'$jack$expression$argument${self.expression_temporary_counter}'
        type_ref = self._copy_type(slot_type if slot_type is not None else operand.type_ref)
        self.expression_preludes[-1].append(HIRVariableDeclaration(
            symbol=HIRVariableSymbol(
                name=name, type_ref=self._copy_type(type_ref), synthetic=True,
                span=source.span,
            ),
            initializer=operand,
            span=source.span,
        ))
        result: HIRExpression = HIRVariableExpression(
            name=name, type_ref=self._copy_type(type_ref),
            read_type=self._read_type(type_ref), span=source.span,
        )
        if slot_type is not None and slot_type.borrow is None:
            # The staged local owns the already copied/constructed value.
            # Using it transfers that value into the slot, even when the
            # source-level contract was `copy`.
            result = HIRMoveExpression(
                expr=result, type_ref=self._copy_type(type_ref),
                read_type=self._read_type(type_ref), span=source.span,
            )
        return result

    def _hir_expression_has_call(self, expression: HIRExpression) -> bool:
        if isinstance(expression, HIRCallExpression):
            return True
        if isinstance(expression, (HIRBorrowExpression, HIRMoveExpression,
                                   HIRDereferenceExpression, HIRUnaryExpression)):
            return self._hir_expression_has_call(expression.expr)
        if isinstance(expression, HIRFieldAccessExpression):
            return self._hir_expression_has_call(expression.target)
        if isinstance(expression, HIRIndexExpression):
            return self._hir_expression_has_call(expression.target) or self._hir_expression_has_call(expression.index)
        if isinstance(expression, HIRSliceExpression):
            return self._hir_expression_has_call(expression.target) or any(
                item is not None and self._hir_expression_has_call(item)
                for item in (expression.start, expression.end)
            )
        if isinstance(expression, HIRCompositeExpression):
            return self._hir_expression_has_call(expression.left) or self._hir_expression_has_call(expression.right)
        if isinstance(expression, HIRStructLiteralExpression):
            return any(
                self._hir_expression_has_call(field.expr)
                for field in expression.fields
            )
        if isinstance(expression, HIRArrayLiteralExpression):
            return any(
                self._hir_expression_has_call(element)
                for element in expression.elements
            )
        if isinstance(expression, HIRArrayRepeatExpression):
            return self._hir_expression_has_call(expression.value)
        if isinstance(expression, HIREnumConstructExpression):
            return any(
                self._hir_expression_has_call(argument)
                for argument in expression.arguments
            )
        if isinstance(expression, HIRFormattedStringExpression):
            return any(
                isinstance(part, HIRExpression)
                and self._hir_expression_has_call(part)
                for part in expression.parts
            )
        if isinstance(expression, HIRMatch):
            return (
                self._hir_expression_has_call(expression.scrutinee)
                or any(
                    arm.expression is not None
                    and self._hir_expression_has_call(arm.expression)
                    for arm in expression.arms
                )
            )
        return False

    def _composite_result_type(
        self, left: HIRExpression, operator: str
    ) -> TypeReference:
        if operator in {'+', '-', '*', '/', '%', '&', '|', '^', '<<', '>>'}:
            return self._copy_type(left.read_type or left.type_ref)
        return TypeReference('bool')

    def _borrow_type(self, inner_type: TypeReference, mode: str) -> TypeReference:
        return TypeReference(
            inner_type.name,
            copy.deepcopy(inner_type.arguments),
            array_size=copy.deepcopy(inner_type.array_size),
            is_slice=inner_type.is_slice,
            borrow=mode,
        )

    def _read_type(self, type_ref: TypeReference) -> TypeReference | None:
        if (
            self._is_borrow_type(type_ref)
            and not self._is_array_type(type_ref)
            and not self._is_slice_type(type_ref)
            and not self._is_view_borrow_type(type_ref)
        ):
            if not borrow_mode_can_read(type_ref.borrow):
                return None
            return self._copy_type(self._element_type(type_ref))
        return self._copy_type(type_ref)

    def _local_hir_name(self, name: str, scope: SemanticScope) -> str:
        """A HIR name for a local that differs from every name visible where it is declared.

        HIR locals are named, and cleanup code is copied to scope exits. A local
        that shadows a visible name gets a fresh name, so a copied statement that
        refers to the outer name cannot reach the inner local.
        """
        if scope.get(name) is None:
            return name
        self.shadow_counter += 1
        return f'{name}$shadow${self.shadow_counter}'

    def _symbol(self, declaration: VariableDeclaration) -> HIRVariableSymbol:
        return HIRVariableSymbol(
            name=declaration.name,
            type_ref=self._copy_type(declaration.type),
            comptime=declaration.comptime,
            public=declaration.public,
            module_name=declaration.module_name,
            source_name=declaration.source_name,
            extern=declaration.extern,
            abi=declaration.abi,
            passing_mode=declaration.passing_mode,
            constant=declaration.constant,
            span=declaration.span,
        )

    def _hir_method_self_parameter(
        self, type_decl: TypeDeclaration, method: FunctionDeclaration
    ) -> VariableDeclaration:
        parameter = copy.deepcopy(self._method_self_parameter(type_decl, method))
        if method.name == 'deinit' and parameter.passing_mode == 'move':
            parameter.type.borrow = 'inout'
        return parameter

    def _copy_type(self, type_ref: TypeReference) -> TypeReference:
        array_size = type_ref.array_size
        if array_size is not None:
            if type(array_size) is LiteralExpression:
                array_size = int(array_size.value)
            elif type(array_size) is not int:
                raise HIRLoweringError(
                    'Runtime HIR array types require a compile-time constant size.',
                    type_ref.span,
                )
        return TypeReference(
            type_ref.name,
            [
                self._copy_type(argument)
                if type(argument) is TypeReference
                else copy.deepcopy(argument)
                for argument in type_ref.arguments
            ],
            array_size=array_size,
            is_slice=type_ref.is_slice,
            borrow=type_ref.borrow,
            pointer_mode=type_ref.pointer_mode,
            nullable=type_ref.nullable,
            span=type_ref.span,
        )

    def _copy_types(self, type_refs: list[TypeReference]) -> list[TypeReference]:
        return [self._copy_type(type_ref) for type_ref in type_refs]

    @contextmanager
    def _statement_context(self, statement: Statement) -> Iterator[None]:
        with self._module_context(
            statement.module_name,
            list(statement.imports),
            list(statement.qualified_imports),
        ):
            yield

    @contextmanager
    def _function_context(self, declaration: FunctionDeclaration) -> Iterator[None]:
        with self._module_context(
            declaration.module_name,
            list(declaration.imports),
            list(declaration.qualified_imports),
        ):
            previous_unsafe_depth = self.unsafe_depth
            self.unsafe_depth = int(declaration.unsafe)
            try:
                yield
            finally:
                self.unsafe_depth = previous_unsafe_depth

    @contextmanager
    def _method_context(
        self, type_decl: TypeDeclaration, method: FunctionDeclaration
    ) -> Iterator[None]:
        with self._module_context(
            type_decl.module_name,
            list(type_decl.imports),
            list(method.qualified_imports or type_decl.qualified_imports),
        ):
            previous_unsafe_depth = self.unsafe_depth
            self.unsafe_depth = int(method.unsafe)
            try:
                yield
            finally:
                self.unsafe_depth = previous_unsafe_depth

    @contextmanager
    def _module_context(
        self,
        module_name: str | None,
        imports: list,
        qualified_imports: list,
    ) -> Iterator[None]:
        previous_module_name = self.current_module_name
        previous_imports = self.current_imports
        previous_qualified_imports = self.current_qualified_imports
        self.current_module_name = module_name
        self.current_imports = imports
        self.current_qualified_imports = qualified_imports
        try:
            yield
        finally:
            self.current_module_name = previous_module_name
            self.current_imports = previous_imports
            self.current_qualified_imports = previous_qualified_imports
