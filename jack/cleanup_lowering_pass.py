from __future__ import annotations

import copy
from dataclasses import dataclass, fields, is_dataclass, replace
from typing import Iterable

RaisedError = str

try:
    from .hir_nodes import (
        HIRAssignment,
        HIRBlock,
        HIRSequence,
        HIRBorrowExpression,
        HIRCallExpression,
        HIRCallTarget,
        HIRCatchArm,
        HIRCatchClause,
        HIRCatchExpression,
        HIRCompositeExpression,
        HIRDeclaration,
        HIRDereferenceExpression,
        HIREnumConstructExpression,
        HIREnumDeclaration,
        HIRExpression,
        HIRExpressionStatement,
        HIRFieldAccessExpression,
        HIRFormattedStringExpression,
        HIRFor,
        HIRFunctionDeclaration,
        HIRGlobalVariable,
        HIRIf,
        HIRIfBranch,
        HIRIndexExpression,
        HIRInitializedSliceExpression,
        HIRLiteralExpression,
        HIRMatch,
        HIRMatchArm,
        HIRMatchBinding,
        HIRMaybeUninitBorrowExpression,
        HIRMaybeUninitTakeExpression,
        HIRMaybeUninitWriteExpression,
        HIRPointerCastExpression,
        HIRPointerOffsetExpression,
        HIRPrint,
        HIRProgram,
        HIRRawAddressExpression,
        HIRRaise,
        HIRRethrow,
        HIRReturn,
        HIRSliceExpression,
        HIRNode,
        HIRStatement,
        HIRArrayLiteralExpression,
        HIRArrayRepeatExpression,
        HIRStructLiteralExpression,
        HIRTry,
        HIRErrorCleanup,
        HIRDefer,
        HIRUnsafeBlock,
        HIRTypeDeclaration,
        HIRVariableDeclaration,
        HIRVariableExpression,
        HIRVariableSymbol,
        HIRViewDeclaration,
        HIRWhile,
    )
    from .ast_nodes import TypeReference
except ImportError:
    from hir_nodes import (
        HIRAssignment,
        HIRBlock,
        HIRSequence,
        HIRBorrowExpression,
        HIRCallExpression,
        HIRCallTarget,
        HIRCatchArm,
        HIRCatchClause,
        HIRCatchExpression,
        HIRCompositeExpression,
        HIRDeclaration,
        HIRDereferenceExpression,
        HIREnumConstructExpression,
        HIREnumDeclaration,
        HIRExpression,
        HIRExpressionStatement,
        HIRFieldAccessExpression,
        HIRFormattedStringExpression,
        HIRFor,
        HIRFunctionDeclaration,
        HIRGlobalVariable,
        HIRIf,
        HIRIfBranch,
        HIRIndexExpression,
        HIRInitializedSliceExpression,
        HIRLiteralExpression,
        HIRMatch,
        HIRMatchArm,
        HIRMatchBinding,
        HIRMaybeUninitBorrowExpression,
        HIRMaybeUninitTakeExpression,
        HIRMaybeUninitWriteExpression,
        HIRPointerCastExpression,
        HIRPointerOffsetExpression,
        HIRPrint,
        HIRProgram,
        HIRRawAddressExpression,
        HIRRaise,
        HIRRethrow,
        HIRReturn,
        HIRSliceExpression,
        HIRNode,
        HIRStatement,
        HIRArrayLiteralExpression,
        HIRArrayRepeatExpression,
        HIRStructLiteralExpression,
        HIRTry,
        HIRErrorCleanup,
        HIRDefer,
        HIRUnsafeBlock,
        HIRTypeDeclaration,
        HIRVariableDeclaration,
        HIRVariableExpression,
        HIRVariableSymbol,
        HIRViewDeclaration,
        HIRWhile,
    )
    from ast_nodes import TypeReference


@dataclass(frozen=True)
class DeferredCleanup:
    """A lowered deferred statement among a scope's cleanup entries.

    Entries are copied to every exit in reverse order; `on_error` entries only
    to exits by a raised error.
    """
    body: tuple[HIRStatement, ...]
    on_error: bool


class CleanupLoweringError(Exception):
    pass


# A fatal error from a callee, among the errors a statement can raise (D22).
FATAL_ERROR = '$fatal'


def lower_hir_static_cleanups(program: HIRProgram) -> HIRProgram:
    return HIRStaticCleanupLoweringPass().lower(program)


class HIRStaticCleanupLoweringPass:
    """Lowers `defer` and `errdefer` into the code that runs at each scope exit.

    Nothing is destroyed implicitly (D15): the only exit actions are deferred
    statements. They are copied, innermost first, before every `return`,
    raise, rethrow and block end that leaves their scope; error exits out of
    expressions, conditions and `try` bodies get an `HIRErrorCleanup` path.
    """
    def __init__(self) -> None:
        self.used_names: set[str] = set()
        # The functions a fatal error can leave (D22).
        self.fatal_crossings: frozenset[str] = frozenset()

    def _hir_statement_raised_errors(
        self, statement: HIRStatement, env: dict[str, TypeReference]
    ) -> list[RaisedError]:
        errors: list[RaisedError] = []
        if isinstance(statement, (HIRGlobalVariable, HIRVariableDeclaration)):
            self._merge_errors(
                errors, self._hir_expression_raised_errors(statement.initializer)
            )
            env[statement.symbol.name] = statement.symbol.type_ref
            if statement.constructor_call is not None:
                self._merge_errors(
                    errors, self._hir_call_raised_errors(statement.constructor_call)
                )
        elif isinstance(statement, HIRAssignment):
            self._merge_errors(
                errors, self._hir_expression_raised_errors(statement.target)
            )
            self._merge_errors(
                errors, self._hir_expression_raised_errors(statement.expr)
            )
        elif isinstance(statement, HIRExpressionStatement):
            self._merge_errors(
                errors, self._hir_expression_raised_errors(statement.expr)
            )
        elif isinstance(statement, HIRRaise):
            self._merge_errors(
                errors, self._hir_expression_raised_errors(statement.expr)
            )
            self._add_error(errors, self._type_name(statement.error_type))
        elif isinstance(statement, HIRPrint):
            self._merge_errors(
                errors, self._hir_expression_raised_errors(statement.expr)
            )
        elif isinstance(statement, HIRReturn):
            self._merge_errors(
                errors, self._hir_expression_raised_errors(statement.expr)
            )
        elif isinstance(statement, HIRIf):
            for branch in statement.branches:
                self._merge_errors(
                    errors, self._hir_expression_raised_errors(branch.condition)
                )
                self._merge_errors(
                    errors,
                    self._hir_statement_list_raised_errors(branch.body, dict(env)),
                )
            if statement.else_body is not None:
                self._merge_errors(
                    errors,
                    self._hir_statement_list_raised_errors(statement.else_body, dict(env)),
                )
        elif isinstance(statement, HIRMatch):
            self._merge_errors(
                errors, self._hir_expression_raised_errors(statement.scrutinee)
            )
            for arm in statement.arms:
                if arm.expression is not None:
                    self._merge_errors(
                        errors, self._hir_expression_raised_errors(arm.expression)
                    )
                if arm.body is not None:
                    self._merge_errors(
                        errors,
                        self._hir_statement_list_raised_errors(arm.body, dict(env)),
                    )
        elif isinstance(statement, HIRWhile):
            self._merge_errors(
                errors,
                self._hir_statement_list_raised_errors(
                    statement.condition_setup, dict(env)
                ),
            )
            self._merge_errors(
                errors, self._hir_expression_raised_errors(statement.condition)
            )
            self._merge_errors(
                errors,
                self._hir_statement_list_raised_errors(statement.body, dict(env)),
            )
        elif isinstance(statement, HIRFor):
            loop_env = dict(env)
            if statement.initializer is not None:
                self._merge_errors(
                    errors,
                    self._hir_statement_raised_errors(
                        statement.initializer, loop_env
                    ),
                )
            if statement.condition is not None:
                self._merge_errors(
                    errors, self._hir_expression_raised_errors(statement.condition)
                )
            self._merge_errors(
                errors,
                self._hir_statement_list_raised_errors(
                    statement.condition_setup, dict(loop_env)
                ),
            )
            if statement.update is not None:
                self._merge_errors(
                    errors,
                    self._hir_statement_raised_errors(statement.update, loop_env),
                )
            self._merge_errors(
                errors,
                self._hir_statement_list_raised_errors(
                    statement.body, dict(loop_env)
                ),
            )
        elif isinstance(statement, HIRErrorCleanup):
            self._merge_errors(
                errors, self._hir_statement_list_raised_errors(statement.body, dict(env))
            )
        elif isinstance(statement, HIRTry):
            try_errors = self._hir_statement_list_raised_errors(
                statement.body, dict(env)
            )
            self._merge_errors(errors, self._uncaught_errors(try_errors, statement.catches))
            for catch in statement.catches:
                catch_env = dict(env)
                if catch.name is not None:
                    catch_env[catch.name] = catch.error_types[0]
                self._merge_errors(
                    errors,
                    self._hir_statement_list_raised_errors(
                        catch.body, catch_env
                    ),
                )
        elif isinstance(statement, (HIRBlock, HIRSequence, HIRUnsafeBlock)):
            self._merge_errors(
                errors,
                self._hir_statement_list_raised_errors(statement.body, dict(env)),
            )
        return errors

    def _hir_expression_raised_errors(
        self, expression: HIRExpression | None
    ) -> list[RaisedError]:
        if expression is None:
            return []
        errors: list[RaisedError] = []
        if isinstance(expression, HIRCallExpression):
            self._merge_errors(errors, self._hir_call_raised_errors(expression))
        elif isinstance(expression, HIRCatchExpression):
            raised = self._hir_statement_list_raised_errors(expression.call_prelude, {})
            self._merge_errors(raised, self._hir_expression_raised_errors(expression.call))
            self._merge_errors(errors, self._uncaught_errors(raised, expression.arms))
            for arm in expression.arms:
                env = {arm.name: arm.error_types[0]} if arm.name is not None else {}
                self._merge_errors(errors, self._hir_statement_list_raised_errors(arm.body, env))
                self._merge_errors(errors, self._hir_expression_raised_errors(arm.value))
        elif isinstance(expression, HIRCompositeExpression):
            self._merge_errors(
                errors, self._hir_expression_raised_errors(expression.left)
            )
            self._merge_errors(
                errors, self._hir_expression_raised_errors(expression.right)
            )
        elif isinstance(expression, HIRFormattedStringExpression):
            for part in expression.parts:
                if isinstance(part, HIRExpression):
                    self._merge_errors(
                        errors, self._hir_expression_raised_errors(part)
                    )
        elif isinstance(expression, HIRStructLiteralExpression):
            for field in expression.fields:
                self._merge_errors(
                    errors, self._hir_expression_raised_errors(field.expr)
                )
        elif isinstance(expression, HIRArrayLiteralExpression):
            for element in expression.elements:
                self._merge_errors(
                    errors, self._hir_expression_raised_errors(element)
                )
        elif isinstance(expression, HIRArrayRepeatExpression):
            self._merge_errors(
                errors, self._hir_expression_raised_errors(expression.value)
            )
        elif isinstance(expression, HIREnumConstructExpression):
            for argument in expression.arguments:
                self._merge_errors(
                    errors, self._hir_expression_raised_errors(argument)
                )
        elif isinstance(expression, HIRMatch):
            self._merge_errors(
                errors, self._hir_expression_raised_errors(expression.scrutinee)
            )
            for arm in expression.arms:
                self._merge_errors(
                    errors, self._hir_expression_raised_errors(arm.expression)
                )
                if arm.body is not None:
                    self._merge_errors(
                        errors,
                        self._hir_statement_list_raised_errors(arm.body, {}),
                    )
        elif isinstance(expression, HIRBorrowExpression):
            self._merge_errors(
                errors, self._hir_expression_raised_errors(expression.expr)
            )
        elif isinstance(expression, HIRDereferenceExpression):
            self._merge_errors(
                errors, self._hir_expression_raised_errors(expression.expr)
            )
        elif isinstance(expression, HIRRawAddressExpression):
            self._merge_errors(
                errors, self._hir_expression_raised_errors(expression.expr)
            )
        elif isinstance(expression, HIRPointerOffsetExpression):
            self._merge_errors(
                errors, self._hir_expression_raised_errors(expression.pointer)
            )
            self._merge_errors(
                errors, self._hir_expression_raised_errors(expression.offset)
            )
        elif isinstance(expression, HIRPointerCastExpression):
            self._merge_errors(
                errors, self._hir_expression_raised_errors(expression.pointer)
            )
        elif isinstance(expression, HIRMaybeUninitWriteExpression):
            self._merge_errors(
                errors, self._hir_expression_raised_errors(expression.slot)
            )
            self._merge_errors(
                errors, self._hir_expression_raised_errors(expression.value)
            )
        elif isinstance(
            expression,
            (HIRMaybeUninitTakeExpression, HIRMaybeUninitBorrowExpression),
        ):
            self._merge_errors(
                errors, self._hir_expression_raised_errors(expression.slot)
            )
        elif isinstance(expression, HIRIndexExpression):
            self._merge_errors(
                errors, self._hir_expression_raised_errors(expression.target)
            )
            self._merge_errors(
                errors, self._hir_expression_raised_errors(expression.index)
            )
        elif isinstance(expression, HIRSliceExpression):
            self._merge_errors(
                errors, self._hir_expression_raised_errors(expression.target)
            )
            self._merge_errors(
                errors, self._hir_expression_raised_errors(expression.start)
            )
            self._merge_errors(
                errors, self._hir_expression_raised_errors(expression.end)
            )
        elif isinstance(expression, HIRInitializedSliceExpression):
            self._merge_errors(
                errors, self._hir_expression_raised_errors(expression.pointer)
            )
            self._merge_errors(
                errors, self._hir_expression_raised_errors(expression.length)
            )
        elif isinstance(expression, HIRFieldAccessExpression):
            self._merge_errors(
                errors, self._hir_expression_raised_errors(expression.target)
            )
        return errors

    def _hir_call_raised_errors(
        self, call: HIRCallExpression
    ) -> list[RaisedError]:
        errors: list[RaisedError] = []
        for argument in call.arguments:
            self._merge_errors(
                errors, self._hir_expression_raised_errors(argument)
            )
        self._merge_errors(errors, self._declared_raised_errors(call.target.raises))
        # A fatal error the callee can let out leaves the caller too, past its
        # handlers but through its cleanups.
        if call.target.name in self.fatal_crossings:
            self._add_error(errors, FATAL_ERROR)
        return errors

    def _declared_raised_errors(
        self, raises: Iterable[TypeReference]
    ) -> list[RaisedError]:
        return [self._type_name(error) for error in raises]

    def _lower_arm_exits(
        self, value, env: dict[str, TypeReference], exit_actions: list[DeferredCleanup],
        return_type: TypeReference | None, *, top: bool = False,
    ):
        """Lower the arms of the catch expressions in a statement (D22). A
        `return` in an arm leaves the enclosing scopes, so it runs their
        cleanups; anything an arm raises is an error of the statement, which
        its guard already cleans up after. Only the statement's expressions are
        visited: the statements nested in it are lowered in their own scopes."""
        if isinstance(value, list):
            lowered = [
                self._lower_arm_exits(item, env, exit_actions, return_type) for item in value
            ]
            return lowered if any(new is not old for new, old in zip(lowered, value)) else value
        if not isinstance(value, HIRNode):
            return value
        if isinstance(value, HIRStatement) and not isinstance(value, HIRExpression) and not top:
            return value
        changes = {}
        for item in fields(value):
            if item.name == 'span':
                continue
            old = getattr(value, item.name)
            new = self._lower_arm_exits(old, env, exit_actions, return_type)
            if new is not old:
                changes[item.name] = new
        if isinstance(value, HIRCatchArm):
            arm_env = {**env, value.name: value.error_types[0]} if value.name is not None else env
            changes['body'] = [
                lowered
                for statement in value.body
                for lowered in self._lower_hir_statement(
                    statement, dict(arm_env),
                    exit_actions if isinstance(statement, HIRReturn) else [],
                    return_type,
                )
            ]
        return replace(value, **changes) if changes else value

    def _uncaught_errors(
        self, errors: Iterable[RaisedError], catches: Iterable[HIRCatchClause]
    ) -> list[RaisedError]:
        """The errors that no handler of a `try` catches."""
        remaining = list(errors)
        for catch in catches:
            if not catch.error_types:
                # Only a cleanup catch-all receives a fatal error.
                remaining = [] if getattr(catch, 'cleanup', False) else [
                    error for error in remaining if error == FATAL_ERROR
                ]
                continue
            caught = {self._type_name(error) for error in catch.error_types}
            remaining = [error for error in remaining if error not in caught]
        return remaining

    def _merge_errors(
        self, target: list[RaisedError], source: Iterable[RaisedError]
    ) -> None:
        for error in source:
            self._add_error(target, error)

    def _add_error(self, target: list[RaisedError], error: RaisedError) -> None:
        if error not in target:
            target.append(error)

    def _type_name(self, type_ref: str | TypeReference) -> str:
        return type_ref if isinstance(type_ref, str) else type_ref.name

    def _next_generated_name(self, prefix: str) -> str:
        index = 1
        while True:
            name = f'{prefix}_{index}'
            if name not in self.used_names:
                self.used_names.add(name)
                return name
            index += 1

    def lower(self, program: HIRProgram) -> HIRProgram:
        self.used_names = self._collect_hir_names(program)
        self.fatal_crossings = program.fatal_crossings

        declaration_replacements: dict[int, HIRDeclaration] = {}
        declarations: list[HIRDeclaration] = []
        for declaration in program.declarations:
            lowered = self._lower_hir_declaration(declaration)
            declaration_replacements[id(declaration)] = lowered
            declarations.append(lowered)

        top_level: list[HIRStatement] = []
        top_level_env: dict[str, TypeReference] = {}
        for statement in program.top_level:
            if isinstance(statement, HIRDeclaration):
                lowered_declaration = declaration_replacements[id(statement)]
                top_level.append(lowered_declaration)
                if isinstance(lowered_declaration, HIRGlobalVariable):
                    top_level_env[
                        lowered_declaration.symbol.name
                    ] = lowered_declaration.symbol.type_ref
                continue
            top_level.extend(
                self._lower_hir_statement(
                    statement,
                    dict(top_level_env),
                    [],
                    return_type=None,
                )
            )

        return HIRProgram(
            declarations=declarations,
            body=[statement for statement in top_level if not isinstance(statement, HIRDeclaration)],
            top_level=top_level,
            entry_module=program.entry_module,
            entry_function_name=program.entry_function_name,
            module_dependencies={
                module: list(dependencies)
                for module, dependencies in program.module_dependencies.items()
            },
            fatal_crossings=program.fatal_crossings,
            body_fatal=program.body_fatal,
            span=program.span,
        )

    def _lower_hir_declaration(self, declaration: HIRDeclaration) -> HIRDeclaration:
        if isinstance(declaration, HIRFunctionDeclaration):
            return self._lower_hir_function(declaration, None)
        if isinstance(declaration, (HIRTypeDeclaration, HIREnumDeclaration)):
            methods: list[HIRFunctionDeclaration] = []
            for method in declaration.methods:
                if not method.extern and method.self_parameter is None:
                    raise CleanupLoweringError(
                        f'Method "{declaration.name}.{method.name}" must declare an explicit self parameter.'
                    )
                methods.append(self._lower_hir_function(method, method.self_parameter))
            return replace(declaration, methods=methods)
        return declaration

    def _lower_hir_function(
        self, function: HIRFunctionDeclaration, self_parameter
    ) -> HIRFunctionDeclaration:
        if function.extern:
            return function
        env: dict[str, TypeReference] = {}
        if self_parameter is not None:
            env['self'] = self_parameter.type_ref
        env.update({parameter.name: parameter.type_ref for parameter in function.parameters})
        return replace(
            function,
            body=self._lower_hir_block(function.body, env, [], function.return_type),
        )

    def _lower_hir_block(
        self,
        statements: Iterable[HIRStatement],
        env: dict[str, TypeReference],
        inherited_actions: list[DeferredCleanup],
        return_type: TypeReference | None,
    ) -> list[HIRStatement]:
        flattened: list[HIRStatement] = []
        for statement in statements:
            if isinstance(statement, HIRSequence):
                flattened.extend(statement.body)
            else:
                flattened.append(statement)
        lowered: list[HIRStatement] = []
        local_actions: list[DeferredCleanup] = []
        cleanup_span = None
        for statement in flattened:
            cleanup_span = statement.span or cleanup_span
            if isinstance(statement, HIRDefer):
                local_actions.append(DeferredCleanup(
                    tuple(self._lower_hir_block(statement.body, dict(env), [], return_type)),
                    statement.on_error,
                ))
                continue
            lowered_statements = self._lower_hir_statement(
                statement,
                env,
                [*inherited_actions, *local_actions],
                return_type,
            )
            lowered.extend(lowered_statements)
            if isinstance(statement, HIRVariableDeclaration):
                env[statement.symbol.name] = statement.symbol.type_ref
            if self._hir_ends_with_terminator(lowered_statements):
                return lowered

        lowered.extend(self._hir_exit_cleanup(local_actions, cleanup_span))
        return lowered

    def _lower_hir_statement(
        self,
        statement: HIRStatement,
        env: dict[str, TypeReference],
        exit_actions: list[DeferredCleanup],
        return_type: TypeReference | None,
    ) -> list[HIRStatement]:
        statement = self._lower_arm_exits(statement, env, exit_actions, return_type, top=True)
        if isinstance(statement, HIRVariableDeclaration):
            errors = self._hir_expression_raised_errors(statement.initializer)
            if statement.constructor_call is not None:
                self._merge_errors(
                    errors,
                    self._hir_call_raised_errors(statement.constructor_call),
                )
            needs_split = bool(
                statement.constructor_call is not None
                and statement.constructor_call.target.raises
            ) or bool(exit_actions and errors)
            if not needs_split:
                return [statement]

            declaration = replace(
                statement,
                initializer=None,
                constructor_call=None,
            )
            initialization: list[HIRStatement] = []
            if statement.initializer is not None:
                initialization.append(
                    HIRAssignment(
                        target=self._hir_variable(
                            statement.symbol.name,
                            statement.symbol.type_ref,
                            statement.span,
                        ),
                        expr=statement.initializer,
                        target_type=copy.deepcopy(statement.symbol.type_ref),
                        span=statement.span,
                    )
                )
            if statement.constructor_call is not None:
                initialization.append(
                    HIRExpressionStatement(
                        expr=statement.constructor_call,
                        span=statement.span,
                    )
                )

            return [declaration, *self._hir_guarded_statements(
                initialization, errors, exit_actions, env, statement.span
            )]

        if isinstance(statement, HIRAssignment):
            errors = self._hir_statement_raised_errors(statement, dict(env))
            return self._hir_guarded_statements(
                [statement], errors, exit_actions, env, statement.span
            )

        if isinstance(statement, HIRExpressionStatement):
            errors = self._hir_expression_raised_errors(statement.expr)
            return self._hir_guarded_statements(
                [statement], errors, exit_actions, env, statement.span
            )

        if isinstance(statement, HIRReturn):
            if not exit_actions:
                return [statement]
            if statement.expr is None:
                return [
                    *self._hir_exit_cleanup(exit_actions, statement.span),
                    statement,
                ]
            if return_type is None:
                raise CleanupLoweringError(
                    'Return statement reached cleanup lowering outside a function.'
                )
            temporary_name = self._next_generated_name('jack_cleanup_return_value')
            temporary = self._hir_uninitialized_temporary(
                temporary_name, return_type, statement.span
            )
            assignment = self._hir_temporary_assignment(
                temporary_name, return_type, statement.expr, statement.span
            )
            evaluated = self._hir_guarded_statements(
                [assignment],
                self._hir_expression_raised_errors(statement.expr),
                exit_actions,
                env,
                statement.span,
            )
            returned = HIRReturn(
                expr=self._hir_variable(temporary_name, return_type, statement.span),
                span=statement.span,
            )
            return [
                temporary,
                *evaluated,
                *self._hir_exit_cleanup(exit_actions, statement.span
                ),
                returned,
            ]

        if isinstance(statement, HIRRaise):
            if not exit_actions:
                return [statement]
            temporary_name = self._next_generated_name('jack_cleanup_error_value')
            temporary = self._hir_uninitialized_temporary(
                temporary_name, statement.error_type, statement.span
            )
            assignment = self._hir_temporary_assignment(
                temporary_name,
                statement.error_type,
                statement.expr,
                statement.span,
            )
            evaluated = self._hir_guarded_statements(
                [assignment],
                self._hir_expression_raised_errors(statement.expr),
                exit_actions,
                env,
                statement.span,
            )
            raised = HIRRaise(
                expr=self._hir_variable(
                    temporary_name, statement.error_type, statement.span
                ),
                error_type=copy.deepcopy(statement.error_type),
                span=statement.span,
            )
            return [
                temporary,
                *evaluated,
                *self._hir_exit_cleanup(exit_actions, statement.span, error_path=True
                ),
                raised,
            ]

        if isinstance(statement, HIRRethrow):
            return [
                *self._hir_exit_cleanup(exit_actions, statement.span, error_path=True
                ),
                statement,
            ]

        if isinstance(statement, HIRPrint):
            return self._hir_guarded_statements(
                [statement],
                self._hir_expression_raised_errors(statement.expr),
                exit_actions,
                env,
                statement.span,
            )

        if isinstance(statement, HIRIf):
            if exit_actions and any(
                self._hir_expression_raised_errors(branch.condition)
                for branch in statement.branches
            ):
                return self._lower_hir_raising_if(
                    statement,
                    env,
                    exit_actions,
                    return_type,
                )
            branches: list[HIRIfBranch] = []
            for branch in statement.branches:
                branches.append(
                    replace(
                        branch,
                        body=self._lower_hir_block(
                            branch.body,
                            dict(env),
                            exit_actions,
                            return_type,
                        ),
                    )
                )
            else_body = None
            if statement.else_body is not None:
                else_body = self._lower_hir_block(
                    statement.else_body,
                    dict(env),
                    exit_actions,
                    return_type,
                )
            return [replace(statement, branches=branches, else_body=else_body)]

        if isinstance(statement, HIRMatch):
            arms = []
            for arm in statement.arms:
                arm_env = dict(env)
                for binding in arm.bindings:
                    if binding.symbol is not None:
                        arm_env[binding.symbol.name] = binding.symbol.type_ref
                arms.append(replace(
                    arm,
                    body=(
                        None
                        if arm.body is None
                        else self._lower_hir_block(
                            arm.body, arm_env, exit_actions, return_type
                        )
                    ),
                ))
            return [replace(statement, arms=arms)]

        if isinstance(statement, HIRWhile):
            if (
                exit_actions
                and self._hir_expression_raised_errors(statement.condition)
            ):
                return self._lower_hir_raising_while(
                    statement,
                    env,
                    exit_actions,
                    return_type,
                )
            return [
                replace(
                    statement,
                    condition_setup=self._lower_hir_block(
                        statement.condition_setup,
                        dict(env),
                        exit_actions,
                        return_type,
                    ),
                    body=self._lower_hir_block(
                        statement.body,
                        dict(env),
                        exit_actions,
                        return_type,
                    ),
                )
            ]

        if isinstance(statement, HIRFor):
            loop_env = dict(env)
            header_errors: list[RaisedError] = []
            if statement.initializer is not None:
                self._merge_errors(
                    header_errors,
                    self._hir_statement_raised_errors(
                        statement.initializer, dict(loop_env)
                    ),
                )
            self._merge_errors(
                header_errors,
                self._hir_expression_raised_errors(statement.condition),
            )
            if statement.update is not None:
                self._merge_errors(
                    header_errors,
                    self._hir_statement_raised_errors(
                        statement.update, dict(loop_env)
                    ),
                )
            needs_desugaring = bool(header_errors or statement.condition_setup)
            if isinstance(statement.initializer, HIRVariableDeclaration):
                if statement.initializer.constructor_call is not None:
                    needs_desugaring = True
                loop_env[
                    statement.initializer.symbol.name
                ] = statement.initializer.symbol.type_ref
            if needs_desugaring:
                return self._lower_hir_for_as_block(
                    statement,
                    env,
                    exit_actions,
                    return_type,
                )
            return [
                replace(
                    statement,
                    body=self._lower_hir_block(
                        statement.body,
                        dict(loop_env),
                        exit_actions,
                        return_type,
                    ),
                )
            ]

        if isinstance(statement, HIRTry):
            try_errors = self._hir_statement_list_raised_errors(
                statement.body, dict(env)
            )
            body = self._lower_hir_block(statement.body, dict(env), [], return_type)
            catches = [
                replace(
                    catch,
                    body=self._lower_hir_block(
                        catch.body,
                        {
                            **env,
                            **(
                                {catch.name: catch.error_types[0]}
                                if catch.name is not None
                                else {}
                            ),
                        },
                        exit_actions,
                        return_type,
                    ),
                )
                for catch in statement.catches
            ]
            # An error no handler catches leaves the enclosing scopes, so a last
            # catch-all runs their cleanups and raises it again.
            if exit_actions and self._uncaught_errors(try_errors, catches):
                catches.append(
                    HIRCatchClause(
                        error_types=[],
                        name=None,
                        body=[
                            *self._hir_exit_cleanup(exit_actions, statement.span, error_path=True),
                            HIRRethrow(span=statement.span),
                        ],
                        cleanup=True,
                        span=statement.span,
                    )
                )
            return [replace(statement, body=body, catches=catches)]

        if isinstance(statement, (HIRBlock, HIRUnsafeBlock)):
            return [
                replace(
                    statement,
                    body=self._lower_hir_block(
                        statement.body,
                        dict(env),
                        exit_actions,
                        return_type,
                    ),
                )
            ]

        raise CleanupLoweringError(
            f'Unknown HIR statement type "{type(statement).__name__}".'
        )

    def _lower_hir_raising_if(
        self,
        statement: HIRIf,
        env: dict[str, TypeReference],
        exit_actions: list[DeferredCleanup],
        return_type: TypeReference | None,
    ) -> list[HIRStatement]:
        lowered_branches = [
            replace(
                branch,
                body=self._lower_hir_block(
                    branch.body,
                    dict(env),
                    exit_actions,
                    return_type,
                ),
            )
            for branch in statement.branches
        ]
        lowered_else = (
            None
            if statement.else_body is None
            else self._lower_hir_block(
                statement.else_body,
                dict(env),
                exit_actions,
                return_type,
            )
        )

        tail = lowered_else
        for branch in reversed(lowered_branches):
            condition = branch.condition
            errors = self._hir_expression_raised_errors(condition)
            if errors:
                temporary_name = self._next_generated_name(
                    'jack_cleanup_condition'
                )
                temporary = self._hir_uninitialized_temporary(
                    temporary_name, TypeReference('bool'), condition.span
                )
                assignment = self._hir_temporary_assignment(
                    temporary_name,
                    TypeReference('bool'),
                    condition,
                    condition.span,
                )
                guarded = self._hir_guarded_statements(
                    [assignment],
                    errors,
                    exit_actions,
                    env,
                    condition.span,
                )
                condition = self._hir_variable(
                    temporary_name, TypeReference('bool'), condition.span
                )
                branch_statement = HIRIf(
                    branches=[replace(branch, condition=condition)],
                    else_body=tail,
                    span=statement.span,
                )
                tail = [temporary, *guarded, branch_statement]
            else:
                tail = [
                    HIRIf(
                        branches=[branch],
                        else_body=tail,
                        span=statement.span,
                    )
                ]
        return tail or []

    def _lower_hir_raising_while(
        self,
        statement: HIRWhile,
        env: dict[str, TypeReference],
        exit_actions: list[DeferredCleanup],
        return_type: TypeReference | None,
    ) -> list[HIRStatement]:
        lowered_body = self._lower_hir_block(
            statement.body,
            dict(env),
            exit_actions,
            return_type,
        )
        return self._hir_while_with_guarded_condition(
            statement.condition,
            lowered_body,
            env,
            exit_actions,
            statement.span,
        )

    def _hir_while_with_guarded_condition(
        self,
        condition: HIRExpression,
        lowered_body: list[HIRStatement],
        env: dict[str, TypeReference],
        exit_actions: list[DeferredCleanup],
        span,
    ) -> list[HIRStatement]:
        temporary_name = self._next_generated_name('jack_cleanup_condition')
        condition_type = TypeReference('bool')
        temporary = self._hir_uninitialized_temporary(
            temporary_name, condition_type, condition.span
        )
        assignment = self._hir_temporary_assignment(
            temporary_name, condition_type, condition, condition.span
        )
        errors = self._hir_expression_raised_errors(condition)
        initial_evaluation = self._hir_guarded_statements(
            [assignment],
            errors,
            exit_actions,
            env,
            condition.span,
        )
        repeated_evaluation = self._hir_guarded_statements(
            [assignment],
            errors,
            exit_actions,
            env,
            condition.span,
        )
        loop = HIRWhile(
            condition=self._hir_variable(
                temporary_name, condition_type, condition.span
            ),
            body=[*lowered_body, *repeated_evaluation],
            span=span,
        )
        return [temporary, *initial_evaluation, loop]

    def _lower_hir_for_as_block(
        self,
        statement: HIRFor,
        env: dict[str, TypeReference],
        exit_actions: list[DeferredCleanup],
        return_type: TypeReference | None,
    ) -> list[HIRStatement]:
        block_env = dict(env)
        lowered_initializer: list[HIRStatement] = []
        if statement.initializer is not None:
            lowered_initializer = self._lower_hir_statement(
                statement.initializer,
                block_env,
                exit_actions,
                return_type,
            )
            if isinstance(statement.initializer, HIRVariableDeclaration):
                symbol = statement.initializer.symbol
                block_env[symbol.name] = symbol.type_ref

        lowered_body = self._lower_hir_block(
            statement.body,
            dict(block_env),
            exit_actions,
            return_type,
        )
        if statement.update is not None:
            lowered_body.extend(
                self._lower_hir_statement(
                    statement.update,
                    dict(block_env),
                    exit_actions,
                    return_type,
                )
            )

        condition = statement.condition or HIRLiteralExpression(
            value=True,
            literal_type='bool',
            type_ref=TypeReference('bool'),
            read_type=TypeReference('bool'),
            span=statement.span,
        )
        if self._hir_expression_raised_errors(condition):
            lowered_loop = self._hir_while_with_guarded_condition(
                condition,
                lowered_body,
                block_env,
                exit_actions,
                statement.span,
            )
        else:
            lowered_loop = [
                HIRWhile(
                    condition=condition,
                    condition_setup=self._lower_hir_block(
                        statement.condition_setup,
                        dict(block_env),
                        exit_actions,
                        return_type,
                    ),
                    body=lowered_body,
                    span=statement.span,
                )
            ]

        return [
            HIRBlock(
                body=[*lowered_initializer, *lowered_loop],
                span=statement.span,
            )
        ]

    def _hir_guarded_statements(
        self,
        statements: list[HIRStatement],
        errors: Iterable[RaisedError],
        exit_actions: list[DeferredCleanup],
        env: dict[str, TypeReference],
        span,
    ) -> list[HIRStatement]:
        # One cleanup path serves every error the statements can raise.
        if not exit_actions or not list(errors):
            return statements
        cleanup = self._hir_exit_cleanup(exit_actions, span, error_path=True)
        if not cleanup:
            return statements
        return [HIRErrorCleanup(body=statements, cleanup=cleanup, span=span)]

    def _hir_exit_cleanup(
        self,
        actions: list[DeferredCleanup],
        span=None,
        *,
        error_path: bool = False,
    ) -> list[HIRStatement]:
        """The deferred statements an exit runs, innermost first.

        Each exit gets its own copy in its own scope; `errdefer` entries run
        only on exits by a raised error.
        """
        return [
            HIRBlock(body=copy.deepcopy(list(action.body)), span=span)
            for action in reversed(actions)
            if error_path or not action.on_error
        ]

    def _hir_uninitialized_temporary(
        self, name: str, type_ref: TypeReference, span
    ) -> HIRVariableDeclaration:
        return HIRVariableDeclaration(
            symbol=HIRVariableSymbol(
                name=name,
                type_ref=copy.deepcopy(type_ref),
                synthetic=True,
                span=span,
            ),
            initialized=False,
            span=span,
        )

    def _hir_temporary_assignment(
        self,
        name: str,
        type_ref: TypeReference,
        expression: HIRExpression,
        span,
    ) -> HIRAssignment:
        return HIRAssignment(
            target=self._hir_variable(name, type_ref, span),
            expr=expression,
            target_type=copy.deepcopy(type_ref),
            span=span,
        )

    def _hir_variable(
        self, name: str, type_ref: TypeReference, span
    ) -> HIRVariableExpression:
        copied_type = copy.deepcopy(type_ref)
        return HIRVariableExpression(
            name=name,
            type_ref=copied_type,
            read_type=copy.deepcopy(copied_type),
            span=span,
        )

    def _hir_statement_list_raised_errors(
        self,
        statements: Iterable[HIRStatement],
        env: dict[str, TypeReference],
    ) -> list[RaisedError]:
        errors: list[RaisedError] = []
        for statement in statements:
            self._merge_errors(
                errors,
                self._hir_statement_raised_errors(statement, env),
            )
        return errors

    def _hir_ends_with_terminator(
        self, statements: list[HIRStatement]
    ) -> bool:
        if not statements:
            return False
        last = statements[-1]
        if isinstance(last, (HIRBlock, HIRSequence)):
            return self._hir_ends_with_terminator(last.body)
        return isinstance(last, (HIRReturn, HIRRaise, HIRRethrow))

    def _collect_hir_names(self, program: HIRProgram) -> set[str]:
        names: set[str] = set()
        for declaration in program.declarations:
            if hasattr(declaration, 'name'):
                names.add(declaration.name)
            if isinstance(declaration, HIRGlobalVariable):
                names.add(declaration.symbol.name)
            elif isinstance(declaration, HIRFunctionDeclaration):
                names.update(parameter.name for parameter in declaration.parameters)
                self._collect_hir_statement_names(declaration.body, names)
            elif isinstance(declaration, HIRTypeDeclaration):
                names.update(field.name for field in declaration.fields)
                for method in declaration.methods:
                    names.add(method.name)
                    names.update(parameter.name for parameter in method.parameters)
                    self._collect_hir_statement_names(method.body, names)
        self._collect_hir_statement_names(program.body, names)
        return names

    def _collect_hir_statement_names(
        self, statements: Iterable[HIRStatement], names: set[str]
    ) -> None:
        for statement in statements:
            if isinstance(statement, HIRVariableDeclaration):
                names.add(statement.symbol.name)
            elif isinstance(statement, HIRIf):
                for branch in statement.branches:
                    self._collect_hir_statement_names(branch.body, names)
                if statement.else_body is not None:
                    self._collect_hir_statement_names(statement.else_body, names)
            elif isinstance(statement, (HIRWhile, HIRFor)):
                self._collect_hir_statement_names(
                    statement.condition_setup, names
                )
                if isinstance(statement, HIRFor):
                    self._collect_hir_statement_names(
                        [
                            part
                            for part in (statement.initializer, statement.update)
                            if part is not None
                        ],
                        names,
                    )
                self._collect_hir_statement_names(statement.body, names)
            elif isinstance(statement, HIRErrorCleanup):
                self._collect_hir_statement_names(statement.body, names)
                self._collect_hir_statement_names(statement.cleanup, names)
            elif isinstance(statement, HIRDefer):
                self._collect_hir_statement_names(statement.body, names)
            elif isinstance(statement, HIRTry):
                self._collect_hir_statement_names(statement.body, names)
                for catch in statement.catches:
                    if catch.name is not None:
                        names.add(catch.name)
                    self._collect_hir_statement_names(catch.body, names)
            elif isinstance(statement, (HIRBlock, HIRSequence, HIRUnsafeBlock)):
                self._collect_hir_statement_names(statement.body, names)
