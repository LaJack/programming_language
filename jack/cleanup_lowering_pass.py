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
        HIRCatchClause,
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
        HIRCatchClause,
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


def lower_hir_static_cleanups(program: HIRProgram) -> HIRProgram:
    return HIRStaticCleanupLoweringPass().lower(program)


class HIRStaticCleanupLoweringPass:
    def __init__(self) -> None:
        self.init_parameters: dict[str, TypeReference] = {}
        self.types: dict[str, HIRTypeDeclaration | HIREnumDeclaration] = {}
        self.functions: dict[str, HIRFunctionDeclaration] = {}
        self.global_variables: dict[str, TypeReference] = {}
        self.used_names: set[str] = set()
        self.drop_flags: dict[str, str] = {}
        self.consuming_self_type: HIRTypeDeclaration | None = None
        # Places with a moved or assigned place strictly below them in the current
        # body. Only these are destroyed field by field, under per-field drop flags.
        self.expanded_places: set[str] = set()
        # One generated destructor per struct type without its own deinit.
        self.drop_functions: dict[str, HIRFunctionDeclaration] = {}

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
            caught = {
                self._type_name(catch.error_type) for catch in statement.catches
            }
            self._merge_errors(
                errors, [error for error in try_errors if error not in caught]
            )
            for catch in statement.catches:
                catch_env = dict(env)
                if catch.name is not None:
                    catch_env[catch.name] = catch.error_type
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
        elif isinstance(expression, (HIRMoveExpression, HIRDereferenceExpression)):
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
        return errors

    def _has_deinit(self, type_ref: TypeReference, seen: set[str] | None = None) -> bool:
        if type_ref.pointer_mode is not None:
            return False
        if type_ref.borrow is not None or type_ref.is_slice:
            return False
        if type_ref.array_size is not None:
            element_type = copy.deepcopy(type_ref)
            element_type.array_size = None
            return self._has_deinit(element_type, seen)
        type_decl = self.types.get(self._type_name(type_ref))
        if not isinstance(type_decl, (HIRTypeDeclaration, HIREnumDeclaration)) or getattr(type_decl, 'extern', False):
            return False
        if any(method.name == 'deinit' for method in type_decl.methods):
            return True
        seen = set(seen or ())
        if type_decl.name in seen:
            return False
        seen.add(type_decl.name)
        fields = (
            type_decl.fields
            if isinstance(type_decl, HIRTypeDeclaration)
            else [field for variant in type_decl.variants for field in variant.fields]
        )
        return any(self._has_deinit(field.type_ref, seen) for field in fields)

    def _declared_raised_errors(
        self, raises: Iterable[TypeReference]
    ) -> list[RaisedError]:
        return [self._type_name(error) for error in raises]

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
        self.types = {
            declaration.name: declaration
            for declaration in program.declarations
            if isinstance(declaration, (HIRTypeDeclaration, HIREnumDeclaration))
        }
        self.functions = {
            declaration.name: declaration
            for declaration in program.declarations
            if isinstance(declaration, HIRFunctionDeclaration)
        }
        self.global_variables = {
            declaration.symbol.name: declaration.symbol.type_ref
            for declaration in program.declarations
            if isinstance(declaration, HIRGlobalVariable)
        }
        self.used_names = self._collect_hir_names(program)

        declaration_replacements: dict[int, HIRDeclaration] = {}
        declarations: list[HIRDeclaration] = []
        for declaration in program.declarations:
            lowered = self._lower_hir_declaration(declaration)
            declaration_replacements[id(declaration)] = lowered
            declarations.append(lowered)

        top_level: list[HIRStatement] = []
        top_level_env: dict[str, TypeReference] = {}
        self.drop_flags = {}
        self.expanded_places = self._hir_expanded_places(program.top_level)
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

        generated = list(self.drop_functions.values())
        return HIRProgram(
            declarations=[*generated, *declarations],
            body=[statement for statement in top_level if not isinstance(statement, HIRDeclaration)],
            top_level=[*generated, *top_level],
            entry_module=program.entry_module,
            entry_function_name=program.entry_function_name,
            module_dependencies={
                module: list(dependencies)
                for module, dependencies in program.module_dependencies.items()
            },
            span=program.span,
        )

    def _lower_hir_declaration(self, declaration: HIRDeclaration) -> HIRDeclaration:
        if isinstance(declaration, HIRFunctionDeclaration):
            if declaration.extern:
                return declaration
            env = dict(self.global_variables)
            env.update(
                {parameter.name: parameter.type_ref for parameter in declaration.parameters}
            )
            self.drop_flags = {}
            self.expanded_places = self._hir_expanded_places(declaration.body)
            move_parameters = [
                parameter for parameter in declaration.parameters
                if parameter.type_ref.borrow is None and self._has_deinit(parameter.type_ref)
            ]
            flag_declarations = [
                flag
                for parameter in move_parameters
                for flag in self._hir_create_drop_flags(
                    parameter.name, parameter.type_ref, True, parameter.span
                )
            ]
            init_names = self._begin_init_parameters(declaration.parameters, flag_declarations)
            body = self._lower_hir_block(
                declaration.body,
                env,
                [*init_names, *(parameter.name for parameter in move_parameters)],
                declaration.return_type,
            )
            if not self._hir_ends_with_terminator(body):
                body.extend(
                    self._hir_cleanup_calls(
                        [parameter.name for parameter in move_parameters],
                        env,
                        declaration.span,
                    )
                )
            return replace(
                declaration,
                body=[*flag_declarations, *body],
            )
        if isinstance(declaration, (HIRTypeDeclaration, HIREnumDeclaration)):
            methods: list[HIRFunctionDeclaration] = []
            for method in declaration.methods:
                if method.extern:
                    methods.append(method)
                    continue
                env = dict(self.global_variables)
                if method.self_parameter is None:
                    raise CleanupLoweringError(
                        f'Method "{declaration.name}.{method.name}" must declare an explicit self parameter.'
                    )
                env['self'] = method.self_parameter.type_ref
                env.update(
                    {parameter.name: parameter.type_ref for parameter in method.parameters}
                )
                self.drop_flags = {}
                self.expanded_places = self._hir_expanded_places(method.body)
                previous_consuming_self = self.consuming_self_type
                self.consuming_self_type = (
                    declaration
                    if isinstance(declaration, HIRTypeDeclaration)
                    and method.name == 'deinit'
                    else None
                )
                move_parameters = [
                    parameter for parameter in method.parameters
                    if parameter.type_ref.borrow is None and self._has_deinit(parameter.type_ref)
                ]
                flag_declarations = [
                    flag
                    for parameter in move_parameters
                    for flag in self._hir_create_drop_flags(
                        parameter.name, parameter.type_ref, True, parameter.span
                    )
                ]
                inherited_names = [parameter.name for parameter in move_parameters]
                if self.consuming_self_type is not None:
                    for field in declaration.fields:
                        if self._has_deinit(field.type_ref):
                            flag_declarations.extend(self._hir_create_drop_flags(
                                f'self.{field.name}', field.type_ref, True,
                                field.span or method.span,
                            ))
                    inherited_names.insert(0, 'self')
                inherited_names[:0] = self._begin_init_parameters(
                    [method.self_parameter, *method.parameters], flag_declarations
                )
                if method.self_parameter.type_ref.borrow == 'inout':
                    self._begin_moved_borrow_places(
                        method.body, {'self'}, flag_declarations, method.span
                    )
                body = self._lower_hir_block(
                    method.body,
                    env,
                    inherited_names,
                    method.return_type,
                )
                if not self._hir_ends_with_terminator(body):
                    body.extend(
                        self._hir_cleanup_calls(
                            inherited_names,
                            env,
                            method.span,
                        )
                    )
                methods.append(
                    replace(
                        method,
                        body=[*flag_declarations, *body],
                    )
                )
                self.consuming_self_type = previous_consuming_self
            return replace(declaration, methods=methods)
        return declaration

    def _lower_hir_block(
        self,
        statements: Iterable[HIRStatement],
        env: dict[str, TypeReference],
        inherited_deinit_names: list[str],
        return_type: TypeReference | None,
    ) -> list[HIRStatement]:
        flattened: list[HIRStatement] = []
        for statement in statements:
            if isinstance(statement, HIRSequence):
                flattened.extend(statement.body)
            else:
                flattened.append(statement)
        statements = flattened
        previous_drop_flags = dict(self.drop_flags)
        lowered: list[HIRStatement] = []
        local_deinit_names: list[str] = []
        cleanup_span = None
        for statement in statements:
            cleanup_span = statement.span or cleanup_span
            if isinstance(statement, HIRDefer):
                local_deinit_names.append(DeferredCleanup(
                    tuple(self._lower_hir_block(statement.body, dict(env), [], return_type)),
                    statement.on_error,
                ))
                continue
            active_deinit_names = [*inherited_deinit_names, *local_deinit_names]
            for moved_place in self._hir_moved_places_in_statement(statement):
                for place in self._drop_places_below(moved_place):
                    lowered.append(self._hir_set_drop_flag(place, False, statement.span))
            # An `&init` place holds no value until its call returns; the callee
            # cleans up after itself if it raises.
            initialized_places = self._hir_initialized_places_in_statement(statement)
            for initialized_place in initialized_places:
                for place in self._drop_places_below(initialized_place):
                    lowered.append(self._hir_set_drop_flag(place, False, statement.span))
            assignment_place = (
                self._hir_place_name(statement.target)
                if isinstance(statement, HIRAssignment)
                else None
            )
            if assignment_place in self.drop_flags:
                statement = self._hir_assign_after_evaluation(
                    statement, assignment_place, lowered,
                    env, active_deinit_names, return_type,
                )
            elif isinstance(statement, HIRAssignment) and self._hir_writes_live_value(statement):
                statement = self._hir_assign_after_evaluation(
                    replace(statement, target=self._hir_stable_target(
                        statement.target, lowered, env, active_deinit_names, return_type,
                    )),
                    None, lowered, env, active_deinit_names, return_type,
                )
            lowered_statements = self._lower_hir_statement(
                statement,
                env,
                active_deinit_names,
                return_type,
            )
            lowered.extend(lowered_statements)

            for initialized_place in (
                {*initialized_places, assignment_place} - {None}
            ):
                for place in self._drop_places_below(initialized_place):
                    lowered.append(self._hir_set_drop_flag(place, True, statement.span))

            if isinstance(statement, HIRVariableDeclaration):
                env[statement.symbol.name] = statement.symbol.type_ref
                if self._has_deinit(statement.symbol.type_ref):
                    local_deinit_names.append(statement.symbol.name)
                    lowered.extend(
                        self._hir_create_drop_flags(
                            statement.symbol.name, statement.symbol.type_ref,
                            statement.initialized, statement.span,
                        )
                    )

            if self._hir_ends_with_terminator(lowered_statements):
                self.drop_flags = previous_drop_flags
                return lowered

        lowered.extend(
            self._hir_cleanup_calls(local_deinit_names, env, cleanup_span)
        )
        self.drop_flags = previous_drop_flags
        return lowered

    def _lower_hir_statement(
        self,
        statement: HIRStatement,
        env: dict[str, TypeReference],
        active_deinit_names: list[str],
        return_type: TypeReference | None,
    ) -> list[HIRStatement]:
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
            ) or bool(active_deinit_names and errors)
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
                initialization, errors, active_deinit_names, env, statement.span
            )]

        if isinstance(statement, HIRAssignment):
            errors = self._hir_statement_raised_errors(statement, dict(env))
            return self._hir_guarded_statements(
                [statement], errors, active_deinit_names, env, statement.span
            )

        if isinstance(statement, HIRExpressionStatement):
            errors = self._hir_expression_raised_errors(statement.expr)
            return self._hir_guarded_statements(
                [statement], errors, active_deinit_names, env, statement.span
            )

        if isinstance(statement, HIRReturn):
            if not active_deinit_names:
                return [statement]
            if statement.expr is None:
                return [
                    *self._hir_cleanup_calls(
                        active_deinit_names, env, statement.span
                    ),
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
                active_deinit_names,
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
                *self._hir_cleanup_calls(
                    active_deinit_names, env, statement.span
                ),
                returned,
            ]

        if isinstance(statement, HIRRaise):
            if not active_deinit_names:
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
                active_deinit_names,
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
                *self._hir_cleanup_calls(
                    active_deinit_names, env, statement.span, error_path=True
                ),
                raised,
            ]

        if isinstance(statement, HIRRethrow):
            return [
                *self._hir_cleanup_calls(
                    active_deinit_names, env, statement.span, error_path=True
                ),
                statement,
            ]

        if isinstance(statement, HIRPrint):
            return self._hir_guarded_statements(
                [statement],
                self._hir_expression_raised_errors(statement.expr),
                active_deinit_names,
                env,
                statement.span,
            )

        if isinstance(statement, HIRIf):
            if active_deinit_names and any(
                self._hir_expression_raised_errors(branch.condition)
                for branch in statement.branches
            ):
                return self._lower_hir_raising_if(
                    statement,
                    env,
                    active_deinit_names,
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
                            active_deinit_names,
                            return_type,
                        ),
                    )
                )
            else_body = None
            if statement.else_body is not None:
                else_body = self._lower_hir_block(
                    statement.else_body,
                    dict(env),
                    active_deinit_names,
                    return_type,
                )
            return [replace(statement, branches=branches, else_body=else_body)]

        if isinstance(statement, HIRMatch):
            arms = []
            for arm in statement.arms:
                arm_env = dict(env)
                active = list(active_deinit_names)
                for binding in arm.bindings:
                    if binding.symbol is None:
                        continue
                    arm_env[binding.symbol.name] = binding.symbol.type_ref
                    if self._has_deinit(binding.symbol.type_ref):
                        active.append(binding.symbol.name)
                arms.append(replace(
                    arm,
                    body=(
                        None
                        if arm.body is None
                        else self._lower_hir_block(
                            arm.body, arm_env, active, return_type
                        )
                    ),
                ))
            return [replace(statement, arms=arms)]

        if isinstance(statement, HIRWhile):
            if (
                active_deinit_names
                and self._hir_expression_raised_errors(statement.condition)
            ):
                return self._lower_hir_raising_while(
                    statement,
                    env,
                    active_deinit_names,
                    return_type,
                )
            return [
                replace(
                    statement,
                    condition_setup=self._lower_hir_block(
                        statement.condition_setup,
                        dict(env),
                        active_deinit_names,
                        return_type,
                    ),
                    body=self._lower_hir_block(
                        statement.body,
                        dict(env),
                        active_deinit_names,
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
                if self._has_deinit(statement.initializer.symbol.type_ref):
                    needs_desugaring = True
                if statement.initializer.constructor_call is not None:
                    needs_desugaring = True
                loop_env[
                    statement.initializer.symbol.name
                ] = statement.initializer.symbol.type_ref
            if needs_desugaring:
                return self._lower_hir_for_as_block(
                    statement,
                    env,
                    active_deinit_names,
                    return_type,
                )
            return [
                replace(
                    statement,
                    body=self._lower_hir_block(
                        statement.body,
                        dict(loop_env),
                        active_deinit_names,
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
                                {catch.name: catch.error_type}
                                if catch.name is not None
                                else {}
                            ),
                        },
                        active_deinit_names,
                        return_type,
                    ),
                )
                for catch in statement.catches
            ]
            if active_deinit_names:
                caught = {self._type_name(catch.error_type) for catch in catches}
                for error_name in try_errors:
                    if error_name in caught:
                        continue
                    catches.append(
                        HIRCatchClause(
                            error_type=TypeReference(error_name),
                            name=None,
                            body=[
                                *self._hir_cleanup_calls(
                                    active_deinit_names, env, statement.span, error_path=True
                                ),
                                HIRRethrow(span=statement.span),
                            ],
                            span=statement.span,
                        )
                    )
                    caught.add(error_name)
            return [replace(statement, body=body, catches=catches)]

        if isinstance(statement, (HIRBlock, HIRUnsafeBlock)):
            return [
                replace(
                    statement,
                    body=self._lower_hir_block(
                        statement.body,
                        dict(env),
                        active_deinit_names,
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
        active_deinit_names: list[str],
        return_type: TypeReference | None,
    ) -> list[HIRStatement]:
        lowered_branches = [
            replace(
                branch,
                body=self._lower_hir_block(
                    branch.body,
                    dict(env),
                    active_deinit_names,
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
                active_deinit_names,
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
                    active_deinit_names,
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
        active_deinit_names: list[str],
        return_type: TypeReference | None,
    ) -> list[HIRStatement]:
        lowered_body = self._lower_hir_block(
            statement.body,
            dict(env),
            active_deinit_names,
            return_type,
        )
        return self._hir_while_with_guarded_condition(
            statement.condition,
            lowered_body,
            env,
            active_deinit_names,
            statement.span,
        )

    def _hir_while_with_guarded_condition(
        self,
        condition: HIRExpression,
        lowered_body: list[HIRStatement],
        env: dict[str, TypeReference],
        active_deinit_names: list[str],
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
            active_deinit_names,
            env,
            condition.span,
        )
        repeated_evaluation = self._hir_guarded_statements(
            [assignment],
            errors,
            active_deinit_names,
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
        active_deinit_names: list[str],
        return_type: TypeReference | None,
    ) -> list[HIRStatement]:
        block_env = dict(env)
        loop_active_names = list(active_deinit_names)
        initializer_cleanup_names: list[str] = []
        lowered_initializer: list[HIRStatement] = []
        if statement.initializer is not None:
            lowered_initializer = self._lower_hir_statement(
                statement.initializer,
                block_env,
                active_deinit_names,
                return_type,
            )
            if isinstance(statement.initializer, HIRVariableDeclaration):
                symbol = statement.initializer.symbol
                block_env[symbol.name] = symbol.type_ref
                if self._has_deinit(symbol.type_ref):
                    loop_active_names.append(symbol.name)
                    initializer_cleanup_names.append(symbol.name)

        lowered_body = self._lower_hir_block(
            statement.body,
            dict(block_env),
            loop_active_names,
            return_type,
        )
        if statement.update is not None:
            lowered_body.extend(
                self._lower_hir_statement(
                    statement.update,
                    dict(block_env),
                    loop_active_names,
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
                loop_active_names,
                statement.span,
            )
        else:
            lowered_loop = [
                HIRWhile(
                    condition=condition,
                    condition_setup=self._lower_hir_block(
                        statement.condition_setup,
                        dict(block_env),
                        loop_active_names,
                        return_type,
                    ),
                    body=lowered_body,
                    span=statement.span,
                )
            ]

        return [
            HIRBlock(
                body=[
                    *lowered_initializer,
                    *lowered_loop,
                    *self._hir_cleanup_calls(
                        initializer_cleanup_names, block_env, statement.span
                    ),
                ],
                span=statement.span,
            )
        ]

    def _hir_guarded_statements(
        self,
        statements: list[HIRStatement],
        errors: Iterable[RaisedError],
        active_deinit_names: list[str],
        env: dict[str, TypeReference],
        span,
    ) -> list[HIRStatement]:
        # One cleanup path serves every error the statements can raise.
        if not active_deinit_names or not list(errors):
            return statements
        cleanup = self._hir_cleanup_calls(active_deinit_names, env, span, error_path=True)
        if not cleanup:
            return statements
        return [HIRErrorCleanup(body=statements, cleanup=cleanup, span=span)]

    def _hir_cleanup_calls(
        self,
        names: list[str],
        env: dict[str, TypeReference],
        span=None,
        *,
        error_path: bool = False,
    ) -> list[HIRStatement]:
        statements: list[HIRStatement] = []
        for name in reversed(names):
            if isinstance(name, DeferredCleanup):
                if error_path or not name.on_error:
                    # Each exit gets its own copy, in its own scope.
                    statements.append(HIRBlock(body=copy.deepcopy(list(name.body)), span=span))
                continue
            if name in self.init_parameters:
                # A normal return hands the initialized value to the caller.
                if error_path:
                    statements.extend(self._hir_cleanup_init_parameter(name, span))
                continue
            if name == 'self' and self.consuming_self_type is not None:
                statements.extend(self._hir_cleanup_consuming_self(span))
                continue
            type_ref = env.get(name)
            if type_ref is None:
                raise CleanupLoweringError(
                    f'Unknown cleanup variable "{name}" during HIR lowering.'
                )
            statements.extend(
                self._hir_cleanup_place(
                    self._hir_variable(name, type_ref, span), type_ref, name, span
                )
            )
        return statements

    def _begin_init_parameters(
        self, parameters: Iterable[HIRVariableSymbol], flags: list[HIRStatement]
    ) -> list[str]:
        """Track what each owning `&init` parameter has initialized so far."""
        self.init_parameters = {}
        names: list[str] = []
        for parameter in parameters:
            if parameter.type_ref.borrow != 'init':
                continue
            owned = replace(parameter.type_ref, borrow=None)
            self.init_parameters[parameter.name] = owned
            if not self._has_deinit(owned):
                continue
            names.append(parameter.name)
            flags.append(self._hir_create_drop_flag(parameter.name, False, parameter.span))
            declaration = self.types.get(self._type_name(owned))
            if owned.array_size is None and isinstance(declaration, HIRTypeDeclaration):
                for field in declaration.fields:
                    if self._has_deinit(field.type_ref):
                        flags.extend(self._hir_create_drop_flags(
                            f'{parameter.name}.{field.name}', field.type_ref, False,
                            field.span or parameter.span,
                        ))
        return names

    def _hir_cleanup_init_parameter(self, name: str, span) -> list[HIRStatement]:
        """Destroy what an `&init` parameter holds when its function raises.

        An object whose initialization did not finish never began its lifetime,
        so its own deinit runs only for a value assigned as a whole.
        """
        owned = self.init_parameters[name]
        borrowed = self._hir_variable(name, replace(owned, borrow='init'), span)
        whole = HIRDereferenceExpression(
            expr=borrowed, type_ref=copy.deepcopy(owned), read_type=copy.deepcopy(owned), span=span,
        )
        declaration = self.types.get(self._type_name(owned))
        if owned.array_size is not None or not isinstance(declaration, HIRTypeDeclaration):
            return self._hir_cleanup_place(whole, owned, name, span)
        fields: list[HIRStatement] = []
        for field in reversed(declaration.fields):
            if not self._has_deinit(field.type_ref):
                continue
            fields.extend(self._hir_cleanup_place(
                HIRFieldAccessExpression(
                    target=borrowed, field_name=field.name, owner_type_name=declaration.name,
                    from_view=False, type_ref=copy.deepcopy(field.type_ref),
                    read_type=copy.deepcopy(field.type_ref), span=field.span or span,
                ),
                field.type_ref, f'{name}.{field.name}', field.span or span,
            ))
        if not any(method.name == 'deinit' for method in declaration.methods):
            return fields
        condition = self._hir_variable(self.drop_flags[name], TypeReference('bool'), span)
        return [HIRIf(
            branches=[HIRIfBranch(
                condition=condition, body=self._hir_cleanup_value(whole, owned, span), span=span,
            )],
            else_body=fields or None,
            span=span,
        )]

    def _hir_init_call_places(self, call: HIRCallExpression) -> list[str]:
        """Places that a call's `&init` parameters and receiver initialize."""
        places: list[str] = []
        for parameter, argument in zip(call.target.parameters, call.arguments):
            if parameter.type_ref.borrow == 'init':
                inner = argument.expr if isinstance(argument, HIRBorrowExpression) else argument
                place = self._hir_place_name(inner)
                if place is not None:
                    places.append(place)
        self_parameter = call.target.self_parameter
        if self_parameter is not None and self_parameter.type_ref.borrow == 'init':
            receiver = call.receiver
            if isinstance(receiver, HIRBorrowExpression):
                receiver = receiver.expr
            place = None if receiver is None else self._hir_place_name(receiver)
            if place is not None:
                places.append(place)
        return places

    def _hir_initialized_places_in_statement(self, statement: HIRStatement) -> set[str]:
        names: set[str] = set()

        def visit(value: object) -> None:
            if isinstance(value, HIRCallExpression):
                names.update(self._hir_init_call_places(value))
            if isinstance(value, (str, int, float, bool, bytes, TypeReference)) or value is None:
                return
            if isinstance(value, (list, tuple)):
                for item in value:
                    visit(item)
                return
            if is_dataclass(value):
                for item in fields(value):
                    if item.name not in {'span', 'body', 'else_body', 'target'}:
                        visit(getattr(value, item.name))

        visit(statement)
        return names

    def _hir_cleanup_consuming_self(self, span) -> list[HIRStatement]:
        assert self.consuming_self_type is not None
        statements: list[HIRStatement] = []
        self_type = TypeReference(self.consuming_self_type.name, borrow='inout')
        receiver = self._hir_variable('self', self_type, span)
        for field in reversed(self.consuming_self_type.fields):
            if not self._has_deinit(field.type_ref):
                continue
            field_expression = HIRFieldAccessExpression(
                target=receiver,
                field_name=field.name,
                owner_type_name=self.consuming_self_type.name,
                from_view=False,
                type_ref=copy.deepcopy(field.type_ref),
                read_type=copy.deepcopy(field.type_ref),
                span=field.span or span,
            )
            statements.extend(self._hir_cleanup_place(
                field_expression, field.type_ref, f'self.{field.name}',
                field.span or span,
            ))
        return statements

    def _hir_cleanup_place(
        self, expression: HIRExpression, type_ref: TypeReference,
        place: str, span,
    ) -> list[HIRStatement]:
        cleanups = self._hir_cleanup_value(expression, type_ref, span, place)
        flag_name = self.drop_flags.get(place)
        if flag_name is None or not cleanups:
            return cleanups
        return [HIRIf(
            branches=[HIRIfBranch(
                condition=self._hir_variable(flag_name, TypeReference('bool'), span),
                body=cleanups,
                span=span,
            )],
            else_body=None,
            span=span,
        )]

    def _hir_cleanup_value(
        self, expression: HIRExpression, type_ref: TypeReference, span,
        place: str | None = None,
    ) -> list[HIRStatement]:
        if type_ref.borrow is not None or type_ref.is_slice:
            return []
        if type_ref.array_size is not None:
            if type(type_ref.array_size) is not int:
                raise CleanupLoweringError('Owned array cleanup requires a normalized extent.')
            element_type = copy.deepcopy(type_ref)
            element_type.array_size = None
            statements: list[HIRStatement] = []
            for index in reversed(range(type_ref.array_size)):
                item = HIRIndexExpression(
                    target=expression,
                    index=HIRLiteralExpression(
                        value=index,
                        literal_type='i32',
                        type_ref=TypeReference('i32'),
                        read_type=TypeReference('i32'),
                        span=span,
                    ),
                    type_ref=copy.deepcopy(element_type),
                    read_type=copy.deepcopy(element_type),
                    span=span,
                )
                child_place = f'{place}[{index}]' if place is not None else None
                if child_place is None:
                    statements.extend(self._hir_cleanup_value(item, element_type, span))
                else:
                    statements.extend(
                        self._hir_cleanup_place(item, element_type, child_place, span)
                    )
            return statements

        type_decl = self.types.get(self._type_name(type_ref))
        if isinstance(type_decl, HIREnumDeclaration):
            arms: list[HIRMatchArm] = []
            for variant in type_decl.variants:
                bindings: list[HIRMatchBinding] = []
                body: list[HIRStatement] = []
                for field_index, field in enumerate(variant.fields):
                    binding_name = self._next_generated_name('jack_enum_drop')
                    symbol = HIRVariableSymbol(
                        name=binding_name,
                        type_ref=copy.deepcopy(field.type_ref),
                        synthetic=True,
                        passing_mode='move',
                        span=span,
                    )
                    bindings.append(HIRMatchBinding(
                        symbol=symbol, field_index=field_index, span=span
                    ))
                    if self._has_deinit(field.type_ref):
                        body.extend(self._hir_cleanup_value(
                            self._hir_variable(binding_name, field.type_ref, span),
                            field.type_ref,
                            span,
                        ))
                arms.append(HIRMatchArm(
                    variant_name=variant.name,
                    discriminant=variant.discriminant,
                    bindings=bindings,
                    body=body,
                    span=span,
                ))
            moved = HIRMoveExpression(
                expr=expression,
                type_ref=copy.deepcopy(type_ref),
                read_type=copy.deepcopy(type_ref),
                span=span,
            )
            return [HIRMatch(
                scrutinee=moved,
                ownership='move',
                arms=arms,
                type_ref=TypeReference('void'),
                read_type=TypeReference('void'),
                span=span,
            )]
        if not isinstance(type_decl, HIRTypeDeclaration) or type_decl.extern:
            return []
        statements: list[HIRStatement] = []
        method = next(
            (candidate for candidate in type_decl.methods if candidate.name == 'deinit'),
            None,
        )
        if method is not None:
            return [
                self._hir_deinit_call(expression, type_ref, type_decl, method, span)
            ]
        if place is None or place not in self.expanded_places:
            return [self._hir_drop_function_call(expression, type_decl, span)]
        for field in reversed(type_decl.fields):
            if not self._has_deinit(field.type_ref):
                continue
            field_expression = HIRFieldAccessExpression(
                target=expression,
                field_name=field.name,
                owner_type_name=type_decl.name,
                from_view=False,
                type_ref=copy.deepcopy(field.type_ref),
                read_type=copy.deepcopy(field.type_ref),
                span=field.span or span,
            )
            child_place = f'{place}.{field.name}' if place is not None else None
            if child_place is None:
                statements.extend(self._hir_cleanup_value(
                    field_expression, field.type_ref, field.span or span
                ))
            else:
                statements.extend(self._hir_cleanup_place(
                    field_expression, field.type_ref, child_place, field.span or span
                ))
        return statements

    def _hir_writes_live_value(self, statement: HIRAssignment) -> bool:
        """An untracked target holds a live value, unless it is raw memory."""
        # Rebinding a borrow local stores a reference, not a value.
        if statement.target_type.borrow is not None or not self._has_deinit(statement.target_type):
            return False
        target = statement.target
        while isinstance(target, (HIRFieldAccessExpression, HIRIndexExpression, HIRDereferenceExpression)):
            if isinstance(target, HIRDereferenceExpression):
                if target.expr.type_ref.pointer_mode is not None:
                    return False
                target = target.expr
            else:
                if target.target.type_ref.pointer_mode is not None:
                    return False
                target = target.target
        return True

    def _hir_stable_target(
        self, target: HIRExpression, lowered: list[HIRStatement],
        env: dict[str, TypeReference], active_deinit_names: list[str],
        return_type: TypeReference | None,
    ) -> HIRExpression:
        """Evaluate a target's indexes and calls once: it is read, then written."""
        def bind(value: HIRExpression) -> HIRVariableExpression:
            name = self._next_generated_name('jack_assign_target')
            symbol = HIRVariableSymbol(
                name=name, type_ref=copy.deepcopy(value.type_ref), synthetic=True, span=value.span,
            )
            env[name] = value.type_ref
            lowered.extend(self._lower_hir_statement(
                HIRVariableDeclaration(symbol=symbol, initializer=value, span=value.span),
                env, active_deinit_names, return_type,
            ))
            return self._hir_variable(name, value.type_ref, value.span)

        if isinstance(target, HIRVariableExpression):
            return target
        if isinstance(target, HIRFieldAccessExpression):
            return replace(target, target=self._hir_stable_target(
                target.target, lowered, env, active_deinit_names, return_type,
            ))
        if isinstance(target, HIRIndexExpression):
            base = self._hir_stable_target(
                target.target, lowered, env, active_deinit_names, return_type,
            )
            index = target.index
            if not isinstance(index, HIRLiteralExpression):
                index = bind(index)
            return replace(target, target=base, index=index)
        if isinstance(target, HIRDereferenceExpression):
            return replace(target, expr=self._hir_stable_target(
                target.expr, lowered, env, active_deinit_names, return_type,
            ))
        if target.type_ref.borrow is not None:
            return bind(target)
        return target

    def _begin_moved_borrow_places(
        self, statements: Iterable[HIRStatement], names: set[str], flags: list[HIRStatement], span,
    ) -> None:
        """A part moved out of `&inout self` is not live until it is reassigned."""
        for place in sorted(self._hir_moved_places_below(statements)):
            if place.split('.')[0].split('[')[0] in names and place not in self.drop_flags:
                flags.append(self._hir_create_drop_flag(place, True, span))

    def _hir_moved_places_below(self, statements: Iterable[HIRStatement]) -> set[str]:
        moved: set[str] = set()

        def visit(value: object) -> None:
            if isinstance(value, HIRMoveExpression):
                place = self._hir_place_name(value.expr)
                if place is not None:
                    moved.add(place)
            if isinstance(value, (str, int, float, bool, bytes, TypeReference)) or value is None:
                return
            if isinstance(value, (list, tuple)):
                for item in value:
                    visit(item)
                return
            if is_dataclass(value):
                for item in fields(value):
                    if item.name != 'span':
                        visit(getattr(value, item.name))

        visit(list(statements))
        return moved

    def _hir_assign_after_evaluation(
        self,
        statement: HIRAssignment,
        place: str | None,
        lowered: list[HIRStatement],
        env: dict[str, TypeReference],
        active_deinit_names: list[str],
        return_type: TypeReference | None,
    ) -> HIRAssignment:
        """Evaluate the new value, then destroy the old one, then store.

        The right-hand side may read the target or raise; until it completes the
        old value stays live, so error cleanup destroys it exactly once. Emits the
        evaluation and destruction into `lowered` and returns the final store.
        """
        span = statement.span
        cleanup = self._hir_cleanup_place(
            statement.target, replace(statement.target_type, borrow=None), place, span
        )
        if not cleanup:
            return statement
        name = self._next_generated_name('jack_assigned')
        value_type = copy.deepcopy(statement.target_type)
        evaluation = HIRVariableDeclaration(
            symbol=HIRVariableSymbol(name=name, type_ref=value_type, synthetic=True, span=span),
            initializer=statement.expr,
            span=span,
        )
        env[name] = value_type
        # The temporary is moved into the target at once, so it is not a local to clean up.
        lowered.extend(self._lower_hir_statement(evaluation, env, active_deinit_names, return_type))
        lowered.extend(cleanup)
        return replace(statement, expr=HIRMoveExpression(
            expr=self._hir_variable(name, value_type, span),
            type_ref=copy.deepcopy(value_type),
            read_type=copy.deepcopy(value_type),
            span=span,
        ))

    def _hir_expanded_places(self, statements: Iterable[HIRStatement]) -> set[str]:
        """Proper prefixes of every place moved or assigned anywhere in `statements`."""
        affected: set[str] = set()

        def visit(value: object) -> None:
            if isinstance(value, HIRMoveExpression):
                place = self._hir_place_name(value.expr)
                if place is not None:
                    affected.add(place)
            if isinstance(value, HIRAssignment):
                place = self._hir_place_name(value.target)
                if place is not None:
                    affected.add(place)
            if isinstance(value, HIRCallExpression):
                affected.update(self._hir_init_call_places(value))
            if isinstance(value, (str, int, float, bool, bytes, TypeReference)) or value is None:
                return
            if isinstance(value, (list, tuple)):
                for item in value:
                    visit(item)
                return
            if is_dataclass(value):
                for item in fields(value):
                    if item.name != 'span':
                        visit(getattr(value, item.name))

        visit(list(statements))
        expanded: set[str] = set()
        for place in affected:
            for index, character in enumerate(place):
                if character in '.[':
                    expanded.add(place[:index])
        return expanded

    def _drop_function(self, type_decl: HIRTypeDeclaration) -> HIRFunctionDeclaration:
        """The generated destructor of a struct without deinit, created on first use."""
        existing = self.drop_functions.get(type_decl.name)
        if existing is not None:
            return existing
        name = self._next_generated_name('$jack$drop$' + ''.join(
            character if character.isalnum() else '$' for character in type_decl.name))
        span = type_decl.span
        parameter = HIRVariableSymbol(
            name='value',
            type_ref=TypeReference(type_decl.name, borrow='inout'),
            synthetic=True,
            span=span,
        )
        # Register before lowering the body so the declaration is unique.
        declaration = HIRFunctionDeclaration(
            name=name,
            parameters=[parameter],
            body=[],
            return_type=TypeReference('void'),
            module_name=type_decl.module_name,
            source_name=f'drop<{type_decl.source_name or type_decl.name}>',
            synthetic=True,
            span=span,
        )
        self.drop_functions[type_decl.name] = declaration
        receiver = self._hir_variable('value', parameter.type_ref, span)
        body: list[HIRStatement] = []
        for field in reversed(type_decl.fields):
            if not self._has_deinit(field.type_ref):
                continue
            body.extend(self._hir_cleanup_value(
                HIRFieldAccessExpression(
                    target=receiver,
                    field_name=field.name,
                    owner_type_name=type_decl.name,
                    from_view=False,
                    type_ref=copy.deepcopy(field.type_ref),
                    read_type=copy.deepcopy(field.type_ref),
                    span=field.span or span,
                ),
                field.type_ref,
                field.span or span,
            ))
        declaration = replace(declaration, body=body)
        self.drop_functions[type_decl.name] = declaration
        return declaration

    def _hir_drop_function_call(
        self, expression: HIRExpression, type_decl: HIRTypeDeclaration, span,
    ) -> HIRExpressionStatement:
        function = self._drop_function(type_decl)
        borrow_type = TypeReference(type_decl.name, borrow='inout')
        call = HIRCallExpression(
            target=HIRCallTarget(
                kind='function',
                name=function.name,
                return_type=TypeReference('void'),
                parameters=list(function.parameters),
                raises=[],
                owner_type_name=None,
            ),
            arguments=[HIRBorrowExpression(
                mode='inout',
                expr=expression,
                type_ref=borrow_type,
                read_type=copy.deepcopy(borrow_type),
                span=span,
            )],
            type_ref=TypeReference('void'),
            read_type=TypeReference('void'),
            span=span,
        )
        return HIRExpressionStatement(expr=call, span=span)

    def _hir_create_drop_flag(
        self, owner_name: str, initialized: bool, span
    ) -> HIRVariableDeclaration:
        flag_name = self._next_generated_name(f'jack_drop_{owner_name}')
        self.drop_flags[owner_name] = flag_name
        return HIRVariableDeclaration(
            symbol=HIRVariableSymbol(
                name=flag_name,
                type_ref=TypeReference('bool'),
                synthetic=True,
                span=span,
            ),
            initializer=HIRLiteralExpression(
                value=initialized,
                literal_type='bool',
                type_ref=TypeReference('bool'),
                read_type=TypeReference('bool'),
                span=span,
            ),
            span=span,
        )

    def _hir_create_drop_flags(
        self, owner_name: str, type_ref: TypeReference,
        initialized: bool, span,
    ) -> list[HIRVariableDeclaration]:
        # A struct without deinit is built field by field, so its own flag stays
        # set and its field flags say what is live.
        built_by_field = (
            not initialized
            and owner_name in self.expanded_places
            and type_ref.array_size is None
            and isinstance(self.types.get(self._type_name(type_ref)), HIRTypeDeclaration)
            and not self.types[self._type_name(type_ref)].extern
            and not any(
                method.name == 'deinit'
                for method in self.types[self._type_name(type_ref)].methods
            )
        )
        declarations = [
            self._hir_create_drop_flag(owner_name, initialized or built_by_field, span)
        ]
        if type_ref.array_size is not None and type(type_ref.array_size) is int:
            element_type = copy.deepcopy(type_ref)
            element_type.array_size = None
            if self._has_deinit(element_type) and owner_name in self.expanded_places:
                for index in range(type_ref.array_size):
                    declarations.extend(self._hir_create_drop_flags(
                        f'{owner_name}[{index}]', element_type, initialized, span
                    ))
            return declarations
        declaration = self.types.get(self._type_name(type_ref))
        if not isinstance(declaration, HIRTypeDeclaration) or declaration.extern:
            return declarations
        if any(method.name == 'deinit' for method in declaration.methods):
            return declarations
        if owner_name not in self.expanded_places:
            return declarations
        for field in declaration.fields:
            if self._has_deinit(field.type_ref):
                declarations.extend(self._hir_create_drop_flags(
                    f'{owner_name}.{field.name}', field.type_ref, initialized,
                    field.span or span,
                ))
        return declarations

    def _hir_set_drop_flag(
        self, owner_name: str, initialized: bool, span
    ) -> HIRAssignment:
        flag_name = self.drop_flags[owner_name]
        return HIRAssignment(
            target=self._hir_variable(flag_name, TypeReference('bool'), span),
            expr=HIRLiteralExpression(
                value=initialized,
                literal_type='bool',
                type_ref=TypeReference('bool'),
                read_type=TypeReference('bool'),
                span=span,
            ),
            target_type=TypeReference('bool'),
            span=span,
        )

    def _hir_place_name(self, expression: HIRExpression) -> str | None:
        if isinstance(expression, HIRVariableExpression):
            return expression.name
        if (
            isinstance(expression, HIRDereferenceExpression)
            and isinstance(expression.expr, HIRVariableExpression)
            and expression.expr.name in self.init_parameters
        ):
            return expression.expr.name
        if isinstance(expression, HIRFieldAccessExpression):
            parent = self._hir_place_name(expression.target)
            return None if parent is None else f'{parent}.{expression.field_name}'
        if isinstance(expression, HIRIndexExpression):
            parent = self._hir_place_name(expression.target)
            if (
                parent is None
                or not isinstance(expression.index, HIRLiteralExpression)
                or type(expression.index.value) is not int
            ):
                return None
            return f'{parent}[{expression.index.value}]'
        return None

    def _drop_places_below(self, place: str) -> list[str]:
        return [
            candidate for candidate in self.drop_flags
            if candidate == place
            or candidate.startswith(f'{place}.')
            or candidate.startswith(f'{place}[')
        ]

    def _hir_moved_places_in_statement(self, statement: HIRStatement) -> set[str]:
        names: set[str] = set()

        def visit(value: object) -> None:
            if isinstance(value, HIRMoveExpression):
                place = self._hir_place_name(value.expr)
                if place is not None:
                    names.add(place)
                    return
                # Moving a temporary consumes the temporary itself, but its
                # construction may have moved owned places into it.
                visit(value.expr)
                return
            if isinstance(value, (str, int, float, bool, bytes, TypeReference)) or value is None:
                return
            if isinstance(value, (list, tuple)):
                for item in value:
                    visit(item)
                return
            if is_dataclass(value):
                for item in fields(value):
                    # Nested blocks lower their own moves on the paths that execute them.
                    if item.name not in {'span', 'body', 'else_body'}:
                        visit(getattr(value, item.name))

        visit(statement)
        return names

    def _hir_deinit_call(
        self,
        receiver: HIRExpression,
        type_ref: TypeReference,
        type_decl: HIRTypeDeclaration,
        method: HIRFunctionDeclaration,
        span=None,
    ) -> HIRExpressionStatement:
        if method is None or method.self_parameter is None:
            raise CleanupLoweringError(
                f'Type "{type_decl.name}" has no valid deinit method.'
            )
        self_type = copy.deepcopy(method.self_parameter.type_ref)
        self_borrow = HIRBorrowExpression(
            mode=self_type.borrow or 'inout',
            expr=receiver,
            type_ref=self_type,
            read_type=copy.deepcopy(self_type),
            span=span,
        )
        target = HIRCallTarget(
            kind='method',
            name=f'{type_decl.name}.deinit',
            return_type=copy.deepcopy(method.return_type),
            parameters=list(method.parameters),
            self_parameter=method.self_parameter,
            raises=list(method.raises),
            owner_type_name=type_decl.name,
            receiver_name=(
                receiver.name
                if isinstance(receiver, HIRVariableExpression)
                else 'jack_cleanup_receiver'
            ),
        )
        call = HIRCallExpression(
            target=target,
            arguments=[],
            receiver=receiver,
            implicit_self_argument=self_borrow,
            type_ref=copy.deepcopy(method.return_type),
            read_type=copy.deepcopy(method.return_type),
            span=span,
        )
        return HIRExpressionStatement(expr=call, span=span)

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
