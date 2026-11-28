import copy
import math
import hashlib
from dataclasses import dataclass
from pathlib import Path
from typing import Callable, Iterable

try:
    from .ast_nodes import MemberExpression
    from .borrow_modes import borrow_assigns_referent, borrow_mode_can_write, borrow_mode_compatible
    from .builtin_types import (
        BUILTIN_TYPE_SPECS,
        bitwise_value,
        adapted_literal_type,
        cast_builtin_value,
        default_builtin_value,
        format_builtin_value,
        is_bool_type,
        is_builtin_type,
        is_bitwise_type,
        is_negatable_type,
        divide_integers,
        is_numeric_type,
        is_raw_byte_type,
    )
    from .ast_nodes import (
        Assignment,
        BorrowExpression,
        CatchClause,
        CompositeExpression,
        UnaryExpression,
        DereferenceExpression,
        EnumDeclaration,
        EnumVariant,
        EnumVariantExpression,
        Expression,
        FormattedStringExpression,
        For,
        FunctionCall,
        FunctionDeclaration,
        If,
        IfBranch,
        ImportBinding,
        ImplementationDeclaration,
        InterfaceDeclaration,
        IndexExpression,
        LiteralExpression,
        ModuleDeclaration,
        Match,
        MatchArm,
        ImportDeclaration,
        Print,
        Raise,
        Rethrow,
        Return,
        SliceExpression,
        SourceSpan,
        ArrayLiteralExpression,
        ArrayRepeatExpression,
        StructLiteralExpression,
        StructLiteralField,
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
        While,
        ErrorSetDeclaration,
        FatalDeclaration,
        CatchArm,
        CatchExpression,
    )
    from .error_sets import expand_error_sets
    from .execution import ExecutionEngine
    from .source_model import FrozenArrayValue, FrozenStructValue, FrozenUnionValue, SpelledName
except ImportError:
    from ast_nodes import MemberExpression
    from borrow_modes import borrow_assigns_referent, borrow_mode_can_write, borrow_mode_compatible
    from builtin_types import (
        BUILTIN_TYPE_SPECS,
        bitwise_value,
        adapted_literal_type,
        cast_builtin_value,
        default_builtin_value,
        format_builtin_value,
        is_bool_type,
        is_builtin_type,
        is_bitwise_type,
        is_negatable_type,
        divide_integers,
        is_numeric_type,
        is_raw_byte_type,
    )
    from ast_nodes import (
        Assignment,
        BorrowExpression,
        CatchClause,
        CompositeExpression,
        UnaryExpression,
        DereferenceExpression,
        EnumDeclaration,
        EnumVariant,
        EnumVariantExpression,
        Expression,
        FormattedStringExpression,
        For,
        FunctionCall,
        FunctionDeclaration,
        If,
        IfBranch,
        ImportBinding,
        ImplementationDeclaration,
        InterfaceDeclaration,
        IndexExpression,
        LiteralExpression,
        ModuleDeclaration,
        Match,
        MatchArm,
        ImportDeclaration,
        Print,
        Raise,
        Rethrow,
        Return,
        SliceExpression,
        SourceSpan,
        ArrayLiteralExpression,
        ArrayRepeatExpression,
        StructLiteralExpression,
        StructLiteralField,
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
        While,
        ErrorSetDeclaration,
        FatalDeclaration,
        CatchArm,
        CatchExpression,
    )
    from error_sets import expand_error_sets
    from execution import ExecutionEngine
    from source_model import FrozenArrayValue, FrozenStructValue, FrozenUnionValue, SpelledName


class CompileTimeError(Exception):
    def __init__(self, message: str, span: SourceSpan | None = None) -> None:
        super().__init__(message)
        self.message = message
        self.span = span


class CompileTimeFeatureNotImplemented(CompileTimeError):
    pass


class ComptimeRaisedError(Exception):
    def __init__(self, type_name: str, payload: LiteralExpression) -> None:
        super().__init__(type_name)
        self.type_name = type_name
        self.payload = payload


class ComptimeArmReturn(CompileTimeError):
    """A `return` in a catch expression arm: it leaves the function from inside
    an expression, so it travels to the call as an exception. Outside a
    function it is reported like any compile-time error."""

    def __init__(self, value: LiteralExpression, span: SourceSpan | None = None) -> None:
        super().__init__('A return in a catch expression arm needs an enclosing function.', span)
        self.value = value


@dataclass(frozen=True)
class TypeLayout:
    size: int
    align: int


@dataclass
class ComptimeStructValue:
    type_ref: TypeReference
    fields: dict[str, LiteralExpression]


@dataclass
class ComptimeUnassigned:
    """Comptime storage that holds no value yet (D2, D14): reading it is an error."""
    type_ref: TypeReference


@dataclass
class ComptimeOpaqueValue:
    type_ref: TypeReference
    value: object = None

    def __deepcopy__(self, memo):
        return ComptimeOpaqueValue(copy.deepcopy(self.type_ref, memo), self.value)


@dataclass
class ComptimeArrayValue:
    # None until an array literal is converted to the array type it initializes.
    element_type: TypeReference | None
    elements: list[LiteralExpression]


@dataclass
class ComptimeEnumValue:
    type_ref: TypeReference
    variant_name: str
    discriminant: int
    fields: list[LiteralExpression]


@dataclass(frozen=True)
class ComptimeUnionField:
    name: str
    type_ref: TypeReference
    span: SourceSpan | None = None


@dataclass(frozen=True)
class ComptimeUnionVariant:
    name: str
    fields: tuple[ComptimeUnionField, ...] = ()
    span: SourceSpan | None = None


@dataclass(frozen=True)
class ComptimeUnionType:
    variants: tuple[ComptimeUnionVariant, ...]
    span: SourceSpan | None = None


@dataclass
class ComptimeVectorValue:
    type_ref: TypeReference
    element_type: TypeReference
    elements: list[LiteralExpression]
    capacity: int = 0
    maximum_capacity: int | None = None


@dataclass
class ComptimeFileValue:
    type_ref: TypeReference
    path: Path
    data: bytes
    position: int = 0
    open: bool = True


@dataclass
class ComptimeStringValue:
    type_ref: TypeReference
    data: bytes


@dataclass
class ComptimeStringBuilderValue:
    type_ref: TypeReference
    data: bytearray


@dataclass
class ComptimeEffects:
    dependencies: dict[Path, str]
    allow_host_io: bool

    def __init__(self, *, allow_host_io: bool = True) -> None:
        self.dependencies = {}
        self.allow_host_io = allow_host_io

    def record_read(self, path: Path, data: bytes) -> None:
        self.dependencies[path] = hashlib.sha256(data).hexdigest()


@dataclass
class ComptimeBorrowValue:
    type_ref: TypeReference
    mutable: bool
    cell: LiteralExpression | None = None
    array: ComptimeArrayValue | None = None
    start: int = 0
    length: int | None = None

    def __deepcopy__(self, memo):
        return ComptimeBorrowValue(
            copy.deepcopy(self.type_ref, memo),
            self.mutable,
            self.cell,
            self.array,
            self.start,
            self.length,
        )

    def window_length(self) -> int:
        if self.array is not None:
            available = len(self.array.elements) - self.start
            return available if self.length is None else self.length
        return 1

    def element_cell(self, index: int) -> LiteralExpression:
        if index < 0 or index >= self.window_length():
            raise CompileTimeError(
                f'Comptime borrow index {index} is out of bounds for length {self.window_length()}.'
            )
        if self.array is not None:
            return self.array.elements[self.start + index]
        if self.cell is None:
            raise CompileTimeError('Comptime borrow has no target.')
        if index != 0:
            raise CompileTimeError('Cannot index past a scalar comptime borrow.')
        return self.cell

    def as_type(self, type_ref: TypeReference) -> 'ComptimeBorrowValue':
        return ComptimeBorrowValue(
            copy.deepcopy(type_ref),
            self.mutable and borrow_mode_can_write(type_ref.borrow),
            self.cell,
            self.array,
            self.start,
            self.length,
        )


def _require_assigned(literal: LiteralExpression, label: str, context: str = 'use') -> None:
    """Comptime reports a read of storage with no value as it happens (D14, D19).
    A struct assigned field by field must have every field assigned."""
    value = literal.value
    if type(value) is ComptimeUnassigned:
        raise CompileTimeError(f'Cannot {context} "{label}" because it is uninitialized.')
    if type(value) is ComptimeStructValue:
        for name, field in value.fields.items():
            if type(field.value) is ComptimeUnassigned:
                raise CompileTimeError(
                    f'Cannot {context} "{label}" because it is partially initialized; '
                    f'"{label}.{name}" has no value.'
                )


def _place_label(expression: object) -> str:
    if type(expression) is str:
        return expression
    if type(expression) is VariableExpression:
        return expression.name
    if isinstance(expression, MemberExpression):
        return f'{_place_label(expression.target)}.{expression.member}'
    if type(expression) is IndexExpression:
        return f'{_place_label(expression.target)}[...]'
    return 'value'


def _clone_comptime_literal(literal: LiteralExpression) -> LiteralExpression:
    value = literal.value
    if value is None or type(value) in {bool, int, float, str, bytes}:
        cloned_value = value
    elif type(value) is TypeReference:
        cloned_value = value.__deepcopy__({})
    elif type(value) is ComptimeBorrowValue:
        cloned_value = ComptimeBorrowValue(
            value.type_ref.__deepcopy__({}),
            value.mutable,
            value.cell,
            value.array,
            value.start,
            value.length,
        )
    elif type(value) is ComptimeOpaqueValue:
        cloned_value = ComptimeOpaqueValue(
            value.type_ref.__deepcopy__({}), value.value
        )
    elif type(value) is ComptimeUnassigned:
        cloned_value = ComptimeUnassigned(value.type_ref.__deepcopy__({}))
    elif type(value) in {
        ComptimeVectorValue,
        ComptimeFileValue,
        ComptimeStringValue,
        ComptimeStringBuilderValue,
    }:
        cloned_value = value
    elif type(value) in {ComptimeUnionField, ComptimeUnionVariant, ComptimeUnionType}:
        cloned_value = value
    else:
        cloned_value = copy.deepcopy(value)
    return LiteralExpression(cloned_value, literal.type, span=literal.span)


class CompileTimeScope:
    def __init__(self, parent: "CompileTimeScope | None" = None) -> None:
        self.parent = parent
        self.variables: dict[str, LiteralExpression] = {}
        self.runtime_constants: set[str] = set()
        self.runtime_names: set[str] = set()
        # Deferred statements of this block, run in reverse when it exits.
        self.deferred: list[Defer] = []
        # Type bindings of this frame that are transparent aliases.
        self.type_aliases: dict[str, SpelledName] = {}

    def declare(self, name: str, value: LiteralExpression) -> None:
        if "." in name:
            raise CompileTimeError(f'Cannot declare dotted comptime name "{name}".')
        if name in self.variables:
            raise CompileTimeError(f'Comptime variable "{name}" is already declared in this scope.')
        self.variables[name] = value

    def declare_type_alias(
        self, name: str, target: TypeReference, use: SpelledName
    ) -> None:
        self.declare(name, LiteralExpression(target, 'type'))
        self.type_aliases[name] = use

    def type_alias_use(self, name: str) -> SpelledName | None:
        """The alias bound to `name`, if the innermost binding is an alias."""
        scope = self._scope_containing(name)
        return None if scope is None else scope.type_aliases.get(name)

    def declare_runtime_constant(self, name: str, value: LiteralExpression) -> None:
        self.declare(name, value)
        self.runtime_constants.add(name)

    def is_runtime_constant(self, name: str) -> bool:
        root = name.split('.', 1)[0]
        scope = self._scope_containing(root)
        return scope is not None and root in scope.runtime_constants

    def assign(self, name: str, value: LiteralExpression) -> bool:
        parts = name.split('.')
        scope = self._scope_containing(parts[0])
        if scope is None:
            return False

        if len(parts) == 1:
            current = scope.variables[parts[0]]
            current.value = value.value
            current.type = value.type
            return True

        current = scope.variables[parts[0]]
        current_path = parts[0]
        for field_name in parts[1:-1]:
            current = self._field_value(current, field_name, current_path, writing=True)
            current_path = f'{current_path}.{field_name}'

        current = self._writable_target(current, current_path)
        struct_value = self._struct_value(current, current_path)
        field_name = parts[-1]
        if field_name not in struct_value.fields:
            raise CompileTimeError(
                f'Comptime value "{current_path}" has no field "{field_name}".'
            )
        current_field = struct_value.fields[field_name]
        current_field.value = value.value
        current_field.type = value.type
        return True

    def get(self, name: str, *, writing: bool = False) -> LiteralExpression | None:
        """The storage `name` denotes; `writing` applies the rules of a write
        to the containers along a dotted path."""
        parts = name.split('.')
        scope = self._scope_containing(parts[0])
        if scope is None:
            return None

        current = scope.variables[parts[0]]
        current_path = parts[0]
        for field_name in parts[1:]:
            current = self._field_value(current, field_name, current_path, writing=writing)
            current_path = f'{current_path}.{field_name}'

        return current

    def _writable_target(self, value: LiteralExpression, current_path: str) -> LiteralExpression:
        """The storage a write through `value` reaches; part of an unassigned
        value cannot be written (D2, D14)."""
        if isinstance(value.value, ComptimeBorrowValue):
            if not value.value.mutable:
                raise CompileTimeError('Cannot assign through a read-only comptime borrow.')
            value = value.value.element_cell(0)
        if type(value.value) is ComptimeUnassigned:
            raise CompileTimeError(
                f'Cannot assign part of "{current_path}" because it is uninitialized; '
                'initialize it as a whole.'
            )
        return value

    def _field_value(
        self, value: LiteralExpression, field_name: str, current_path: str, *, writing: bool = False
    ) -> LiteralExpression:
        if writing:
            value = self._writable_target(value, current_path)
        elif isinstance(value.value, ComptimeBorrowValue):
            value = value.value.element_cell(0)
        if type(value.value) is ComptimeUnassigned:
            raise CompileTimeError(f'Cannot use "{current_path}" because it is uninitialized.')
        struct_value = self._struct_value(value, current_path)
        if field_name not in struct_value.fields:
            raise CompileTimeError(
                f'Comptime value "{current_path}" has no field "{field_name}".'
            )
        return struct_value.fields[field_name]

    def _struct_value(self, value: LiteralExpression, current_path: str) -> ComptimeStructValue:
        if type(value.value) is not ComptimeStructValue:
            raise CompileTimeError(f'Comptime value "{current_path}" is not a struct value.')
        return value.value

    def contains(self, name: str) -> bool:
        return self.get(name) is not None

    def contains_root(self, name: str) -> bool:
        root = name.split('.', 1)[0]
        return self._scope_containing(root) is not None

    def _scope_containing(self, name: str) -> "CompileTimeScope | None":
        if name in self.runtime_names:
            return None
        if name in self.variables:
            return self
        if self.parent is not None:
            return self.parent._scope_containing(name)
        return None


ComptimePrintHandler = Callable[[str], None]
ComptimeExternHandler = Callable[..., object]


def apply_compile_time_pass(
    ast: list[Statement],
    print_handler: ComptimePrintHandler | None = print,
    externs: dict[str, ComptimeExternHandler] | None = None,
    effects: ComptimeEffects | None = None,
) -> list[Statement]:
    return CompileTimePass(print_handler, externs=externs, effects=effects).apply(ast)


class CompileTimePass:
    LOOP_ITERATION_LIMIT = 10000
    TYPE_LAYOUT_QUERY_FUNCTIONS = {'sizeof', 'alignof'}

    def __init__(
        self,
        print_handler: ComptimePrintHandler | None = print,
        externs: dict[str, ComptimeExternHandler] | None = None,
        effects: ComptimeEffects | None = None,
    ) -> None:
        self.print_handler = print_handler
        self.comptime_externs = externs or {}
        self.effects = effects or ComptimeEffects()
        self.executor = CompileTimeExecutor(self)
        self.functions: dict[str, FunctionDeclaration] = {}
        self.types: dict[str, TypeDeclaration] = {}
        # The errors each module declares fatal (D22).
        self.fatal_errors: dict[str | None, set[str]] = {}
        self.interfaces: dict[str, InterfaceDeclaration] = {}
        self.implementations: list[ImplementationDeclaration] = []
        self.variant_names: dict[tuple[str, tuple[tuple[str, object, str], ...]], str] = {}
        self.type_variant_names: dict[tuple[str, tuple[tuple[str, object, str], ...]], str] = {}
        self.synthetic_counter = 0
        self.generated_variants: list[FunctionDeclaration] = []
        self.generated_types: list[TypeDeclaration] = []
        # Receivers whose interface methods dispatch through a constraint, by
        # spelled receiver name, and the constraints of the type parameters in
        # scope, so locals of a constrained parameter type dispatch too.
        self.active_interface_dispatch: dict[str, set[str]] = {}
        self.active_type_constraints: dict[str, set[str]] = {}
        self.prospective_computed_types: set[str] = set()
        self.literal_conversion_cache: dict[tuple[str, str, object], object] = {}

    def apply(self, ast: list[Statement]) -> list[Statement]:
        expand_error_sets(ast)
        for node in ast:
            if type(node) is FatalDeclaration:
                self.fatal_errors.setdefault(node.module_name, set()).update(
                    error.name for error in node.errors
                )
        self._register_declarations(ast)
        self._validate_interface_contracts(allow_prospective=True)
        self._validate_generic_copy_contracts(ast)
        lowered = self._apply_statements(ast, CompileTimeScope())
        self._validate_interface_contracts()
        lowered_types = [node for node in lowered if type(node) in {TypeDeclaration, EnumDeclaration}]
        lowered_rest = [node for node in lowered if type(node) not in {TypeDeclaration, EnumDeclaration}]
        runtime_ast = [
            *lowered_types,
            *self.generated_types,
            *self.generated_variants,
            *lowered_rest,
        ]
        self._infer_all_raises(runtime_ast)
        return runtime_ast

    def _register_declarations(self, ast: Iterable[Statement]) -> None:
        nodes = list(ast)
        for node in nodes:
            if type(node) is FunctionDeclaration:
                self.functions[node.name] = node
            elif type(node) in {TypeDeclaration, EnumDeclaration}:
                self.types[node.name] = node
            elif type(node) is InterfaceDeclaration:
                self.interfaces[node.name] = node
            elif type(node) is ImplementationDeclaration:
                self.implementations.append(node)
            elif (
                type(node) is VariableDeclaration
                and node.comptime
                and node.type.name == 'type'
            ):
                self.prospective_computed_types.add(node.name)
        for implementation in self.implementations:
            declaration = self.types.get(implementation.type_name)
            if declaration is None or declaration.parameters or implementation.parameters:
                continue
            for method in implementation.methods:
                concrete = copy.deepcopy(method)
                concrete.interface_name = implementation.interface.name
                concrete.source_name = method.source_name or method.name
                concrete.name = f'{implementation.interface.name}${method.name}'
                self._mark_implementation_calls(
                    concrete, implementation.interface.name
                )
                self._replace_self_in_function(concrete, declaration.name)
                declaration.methods.append(concrete)

    def _replace_self_in_function(
        self, declaration: FunctionDeclaration, self_name: str
    ) -> None:
        refs = [declaration.return_type, *declaration.raises]
        if declaration.self_parameter is not None:
            refs.append(declaration.self_parameter.type)
        refs.extend(parameter.type for parameter in declaration.parameters)
        for type_ref in refs:
            self._replace_self_type(type_ref, self_name)

    def _replace_self_type(self, type_ref: TypeReference, self_name: str) -> None:
        if type_ref.name in {'Self', 'self'}:
            type_ref.name = self_name
        for argument in type_ref.arguments:
            if type(argument) is TypeReference:
                self._replace_self_type(argument, self_name)

    def _mark_implementation_calls(
        self, declaration: FunctionDeclaration, interface_name: str
    ) -> None:
        interface = self.interfaces.get(interface_name)
        method_names = (
            {method.name for method in interface.methods}
            if interface is not None else set()
        )
        seen: set[int] = set()

        def visit(value: object) -> None:
            if value is None or isinstance(value, (str, int, float, bool, SourceSpan)):
                return
            identity = id(value)
            if identity in seen:
                return
            seen.add(identity)
            if type(value) is FunctionCall and '.' in value.function_name:
                if value.function_name.rsplit('.', 1)[1] in method_names:
                    value.interface_name = interface_name
            if isinstance(value, (list, tuple)):
                for item in value:
                    visit(item)
            elif hasattr(value, '__dict__'):
                for item in vars(value).values():
                    visit(item)

        visit(declaration.body)

    def _validate_generic_copy_contracts(self, ast: Iterable[Statement]) -> None:
        for node in ast:
            functions: list[
                tuple[FunctionDeclaration, dict[str, VariableDeclaration]]
            ] = []
            if type(node) is FunctionDeclaration:
                functions.append((node, {}))
            elif type(node) is TypeDeclaration:
                inherited = {
                    parameter.name: parameter
                    for parameter in node.parameters
                    if parameter.comptime and parameter.type.name == 'type'
                }
                functions.extend((method, inherited) for method in node.methods)
            elif type(node) is ImplementationDeclaration:
                inherited = {
                    parameter.name: parameter
                    for parameter in node.parameters
                    if parameter.comptime and parameter.type.name == 'type'
                }
                functions.extend((method, inherited) for method in node.methods)
            for declaration, inherited in functions:
                type_parameters = {
                    **inherited,
                    **{
                    parameter.name: parameter
                    for parameter in declaration.parameters
                    if parameter.comptime and parameter.type.name == 'type'
                    },
                }

    def _parameter_has_constraint(
        self, parameter: VariableDeclaration, interface_name: str
    ) -> bool:
        return any(
            constraint.name == interface_name
            or constraint.name.rsplit('$', 1)[-1] == interface_name
            for constraint in parameter.constraints
        )

    def _validate_interface_contracts(self, allow_prospective: bool = False) -> None:
        seen: set[tuple[str, str]] = set()
        for implementation in self.implementations:
            type_decl = self.types.get(implementation.type_name)
            interface = self.interfaces.get(implementation.interface.name)
            if type_decl is None:
                if allow_prospective and implementation.type_name in self.prospective_computed_types:
                    continue
                raise CompileTimeError(
                    f'Unknown implementation type "{implementation.type_name}".',
                    implementation.span,
                )
            if interface is None:
                raise CompileTimeError(
                    f'Unknown interface "{implementation.interface.name}".',
                    implementation.span,
                )
            key = (implementation.type_name, implementation.interface.name)
            if key in seen:
                raise CompileTimeError(
                    f'Duplicate implementation of "{implementation.interface.name}" '
                    f'for "{implementation.type_name}".',
                    implementation.span,
                )
            seen.add(key)
            if implementation.module_name not in {type_decl.module_name, interface.module_name}:
                raise CompileTimeError(
                    'An implementation must be declared in the module owning its type or interface.',
                    implementation.span,
                )
            requirements = {method.name: method for method in interface.methods}
            entries: dict[str, FunctionDeclaration | None] = {}
            for use in implementation.uses:
                if use.name in entries:
                    raise CompileTimeError(f'Duplicate implementation entry "{use.name}".', use.span)
                entries[use.name] = None
            for method in implementation.methods:
                if method.name in entries:
                    raise CompileTimeError(f'Duplicate implementation entry "{method.name}".', method.span)
                entries[method.name] = method
            unknown = sorted(set(entries) - set(requirements))
            missing = sorted(set(requirements) - set(entries))
            if unknown:
                raise CompileTimeError(
                    f'Interface "{implementation.interface.name}" has no method "{unknown[0]}".',
                    implementation.span,
                )
            if missing:
                raise CompileTimeError(
                    f'Implementation of "{implementation.interface.name}" is missing method "{missing[0]}".',
                    implementation.span,
                )
            inherent = {method.name: method for method in type_decl.methods}
            for name, supplied in entries.items():
                candidate = supplied or inherent.get(name)
                if candidate is None:
                    raise CompileTimeError(
                        f'No visible inherent method "{name}" exists for use.', implementation.span
                    )
                if self._interface_signature_key(requirements[name]) != self._interface_signature_key(candidate):
                    raise CompileTimeError(
                        f'Method "{name}" does not match interface '
                        f'"{implementation.interface.name}".', candidate.span,
                    )

    def _interface_signature_key(self, method: FunctionDeclaration) -> tuple[object, ...]:
        parameters = [method.self_parameter, *method.parameters]
        return (
            self._constraint_type_key(method.return_type),
            tuple(
                (
                    parameter.comptime,
                    self._constraint_type_key(parameter.type),
                )
                for parameter in parameters if parameter is not None
            ),
            tuple(self._constraint_type_key(error) for error in method.raises),
            method.raises_inferred,
            method.unsafe,
        )

    def _constraint_type_key(self, type_ref: TypeReference) -> str:
        name = 'Self' if type_ref.name in {'self', 'Self'} else type_ref.name
        if type_ref.arguments:
            name += '(' + ','.join(
                self._constraint_type_key(argument)
                if type(argument) is TypeReference else repr(argument)
                for argument in type_ref.arguments
            ) + ')'
        if type_ref.array_size is not None:
            size = (
                type_ref.array_size.value
                if type(type_ref.array_size) is LiteralExpression
                else type_ref.array_size
            )
            name += f'[{size}]'
        elif type_ref.is_slice:
            name += '[]'
        if type_ref.borrow is not None:
            name = f'&{type_ref.borrow} {name}'
        return name

    def _apply_statements(
        self, ast: Iterable[Statement], scope: CompileTimeScope
    ) -> list[Statement]:
        # Locals registered for interface dispatch are visible only in their block.
        enclosing_dispatch = self.active_interface_dispatch
        try:
            return self._apply_statement_list(ast, scope)
        finally:
            self.active_interface_dispatch = enclosing_dispatch

    def _apply_statement_list(
        self, ast: Iterable[Statement], scope: CompileTimeScope
    ) -> list[Statement]:
        lowered: list[Statement] = []

        for node in ast:
            try:
                statements = self._apply_statement(node, scope)
            except CompileTimeError as err:
                self._attach_error_span(err, node)
                raise
            self._inherit_statement_metadata(node, statements)
            lowered.extend(statements)
            if type(node) is VariableDeclaration and not node.comptime and not node.constant:
                scope.runtime_names.add(node.name)

        return lowered

    def _attach_error_span(self, err: CompileTimeError, node: object) -> None:
        if err.span is None:
            err.span = getattr(node, 'span', None)

    def _inherit_statement_metadata(
        self, source: Statement, statements: Iterable[Statement]
    ) -> None:
        for statement in statements:
            if getattr(statement, 'span', None) is None:
                statement.span = getattr(source, 'span', None)
            if getattr(statement, 'module_name', None) is None:
                statement.module_name = getattr(source, 'module_name', None)
            if getattr(statement, 'source_name', None) is None:
                statement.source_name = getattr(source, 'source_name', None)
            if not getattr(statement, 'imports', []):
                statement.imports = list(getattr(source, 'imports', []))
            if not getattr(statement, 'qualified_imports', []):
                statement.qualified_imports = list(getattr(source, 'qualified_imports', []))

    def _apply_statement(self, node: Statement, scope: CompileTimeScope) -> list[Statement]:
        if type(node) in {ModuleDeclaration, ImportDeclaration}:
            return []
        if type(node) is InterfaceDeclaration:
            # No implementation could satisfy such a requirement; reject it where declared.
            for method in node.methods:
                if method.comptime:
                    raise CompileTimeFeatureNotImplemented(
                        f'Comptime methods are not implemented yet: {node.name}.{method.name}.'
                    )
                if any(parameter.comptime for parameter in method.parameters):
                    raise CompileTimeFeatureNotImplemented(
                        f'Comptime method parameters are not implemented yet: {node.name}.{method.name}.'
                    )
            return [copy.deepcopy(node)]
        if type(node) is ImplementationDeclaration:
            return [] if node.parameters else [copy.deepcopy(node)]
        if type(node) in {ViewDeclaration, ErrorSetDeclaration, FatalDeclaration}:
            return [copy.deepcopy(node)]
        if type(node) is EnumDeclaration:
            if node.parameters:
                return []
            methods = [
                self._runtime_method_declaration(
                    method, scope, owner_type=TypeReference(node.name), owner_source_name=node.name
                )
                for method in node.methods
            ]
            variants = [
                EnumVariant(
                    variant.name,
                    [self._runtime_variable_declaration(p, scope) for p in variant.parameters],
                    span=variant.span,
                )
                for variant in node.variants
            ]
            return [EnumDeclaration(
                node.name,
                variants,
                methods=methods,
                public=node.public,
                module_name=node.module_name,
                source_name=node.source_name,
                imports=list(node.imports),
                qualified_imports=list(node.qualified_imports),
                span=node.span,
            )]
        if type(node) is VariableDeclaration:
            return self._apply_variable_declaration(node, scope)
        if type(node) is Assignment:
            return self._apply_assignment(node, scope)
        if type(node) is If:
            return self._apply_if(node, scope)
        if type(node) is Match:
            scrutinee_prelude, scrutinee = self._apply_expression(node.scrutinee, scope)
            arms = []
            for arm in node.arms:
                if arm.expr is not None:
                    prelude, expr = self._apply_expression(arm.expr, CompileTimeScope(scope))
                    if prelude:
                        raise CompileTimeError('Match expression arms cannot require runtime preludes yet.')
                    arms.append(MatchArm(arm.variant_name, copy.deepcopy(arm.bindings), expr=expr))
                else:
                    arms.append(MatchArm(
                        arm.variant_name, copy.deepcopy(arm.bindings),
                        body=self._apply_statements(arm.body or [], CompileTimeScope(scope)),
                    ))
            return [*scrutinee_prelude, Match(scrutinee, arms)]
        if type(node) is While:
            return self._apply_while(node, scope)
        if type(node) is For:
            return self._apply_for(node, scope)
        if type(node) is Try:
            return self._apply_try(node, scope)
        if type(node) is Defer:
            if node.comptime:
                raise CompileTimeError('A deferred statement cannot be marked comptime.', node.span)
            body = self._apply_statements(node.body, CompileTimeScope(scope))
            return [Defer(body, node.on_error, span=node.span)]
        if type(node) is Block:
            self._validate_lexical_block(node)
            if node.comptime:
                try:
                    self.executor._execute_statement(node, scope, allow_return=False)
                except ComptimeRaisedError as err:
                    raise CompileTimeError(f'Unhandled comptime error "{err.type_name}".') from err
                return []
            return [Block(self._apply_statements(node.body, CompileTimeScope(scope)))]
        if type(node) is UnsafeBlock:
            if node.comptime:
                raise CompileTimeError('unsafe blocks cannot be comptime.')
            return [UnsafeBlock(self._apply_statements(node.body, CompileTimeScope(scope)))]
        if type(node) is Print:
            return self._apply_print_statement(node, scope)
        if type(node) is FunctionDeclaration:
            return self._apply_function_declaration(node, scope)
        if type(node) is FunctionCall:
            if node.comptime:
                self._eval_comptime_method_call(node, scope)
                return []
            prelude, call = self._apply_function_call(node, scope)
            return [*prelude, call]
        if type(node) is CatchExpression:
            if node.comptime:
                self._eval_comptime_statement(node, scope)
                return []
            prelude, expression = self._apply_catch_expression(node, scope)
            return [*prelude, expression]
        if type(node) is Raise:
            if node.comptime:
                returned = self._eval_comptime_statement(node, scope)
                if returned is not None:
                    raise CompileTimeError('Return is not allowed in a comptime raise statement.')
                return []
            prelude, expr = self._apply_expression(node.expr, scope)
            return [*prelude, Raise(expr)]
        if type(node) is Rethrow:
            if node.comptime:
                returned = self._eval_comptime_statement(node, scope)
                if returned is not None:
                    raise CompileTimeError('Return is not allowed in a comptime rethrow statement.')
                return []
            return [copy.deepcopy(node)]
        if node.comptime:
            raise CompileTimeFeatureNotImplemented(
                f'Comptime {type(node).__name__} statements are not implemented yet.'
            )
        if type(node) is TypeDeclaration:
            return self._apply_type_declaration(node, scope)
        if type(node) is Return:
            if node.expr is None:
                return [Return()]
            prelude, expr = self._apply_expression(node.expr, scope)
            return [*prelude, Return(expr)]

        raise CompileTimeError(f'Unknown statement type "{type(node).__name__}".')

    def _validate_lexical_block(self, block: Block) -> None:
        for statement in block.body:
            if isinstance(statement, (
                ModuleDeclaration, ImportDeclaration, FunctionDeclaration,
                TypeDeclaration, EnumDeclaration, InterfaceDeclaration,
                ImplementationDeclaration, ViewDeclaration, ErrorSetDeclaration,
                FatalDeclaration,
            )) or statement.public or getattr(statement, 'extern', False):
                raise CompileTimeError('Module-level declarations are not allowed in lexical blocks.', statement.span)
            if isinstance(statement, VariableDeclaration) and (
                statement.constant or self._is_type_type(statement.type)
            ):
                raise CompileTimeError('Local constant and type declarations are not supported.', statement.span)

    def _apply_variable_declaration(
        self, declaration: VariableDeclaration, scope: CompileTimeScope
    ) -> list[Statement]:
        runtime_type = self._apply_type_reference(declaration.type, scope)
        if getattr(declaration, 'extern', False):
            if declaration.comptime:
                raise CompileTimeError(f'Extern variable "{declaration.name}" cannot be comptime.')
            if declaration.expr is not None or declaration.constructor_args is not None:
                raise CompileTimeError(
                    f'Extern variable "{declaration.name}" cannot have an initializer or constructor arguments.'
                )
            return [
                VariableDeclaration(
                    declaration.name,
                    runtime_type,
                    public=declaration.public,
                    extern=True,
                    abi=declaration.abi,
                )
            ]
        if self._is_void_type(runtime_type):
            raise CompileTimeError(f'Variable "{declaration.name}" cannot have type "void".')
        if declaration.expr is not None and declaration.constructor_args is not None:
            raise CompileTimeError(
                f'Variable "{declaration.name}" cannot have both an initializer and constructor arguments.'
            )
        if declaration.comptime and self._is_type_type(runtime_type):
            return self._apply_computed_type_declaration(declaration, scope)
        if declaration.constant:
            if not declaration.comptime_initializer or declaration.expr is None:
                raise CompileTimeError(
                    f'Const declaration "{declaration.name}" requires a comptime initializer.'
                )
            if declaration.constructor_args is not None:
                raise CompileTimeError('Const declarations cannot use constructor syntax.')
            value = self._eval_comptime_expression(declaration.expr, scope)
            value = LiteralExpression(
                self._cast_comptime(value.value, runtime_type, source_type=value.type),
                self._type_name(runtime_type),
            )
            frozen = self._freeze_runtime_constant(value, runtime_type)
            scope.declare_runtime_constant(declaration.name, copy.deepcopy(value))
            return [VariableDeclaration(
                declaration.name,
                runtime_type,
                LiteralExpression(frozen, self._type_name(runtime_type)),
                public=declaration.public,
                constant=True,
                comptime_initializer=True,
                span=declaration.span,
            )]
        if declaration.comptime:
            if declaration.expr is None:
                value = self._declared_comptime_value(declaration, runtime_type, scope)
            else:
                value = self._eval_comptime_expression(declaration.expr, scope)
                value = LiteralExpression(
                    self._cast_comptime(value.value, runtime_type, source_type=value.type),
                    self._type_name(runtime_type),
                )
            scope.declare(declaration.name, value)
            if declaration.constructor_args is not None:
                self._eval_comptime_method_call(
                    FunctionCall(f'{declaration.name}.init', declaration.constructor_args),
                    scope,
                )
            return []

        constraints = self.active_type_constraints.get(declaration.type.name)
        if constraints:
            self.active_interface_dispatch = {
                **self.active_interface_dispatch, declaration.name: set(constraints),
            }
        constructor_prelude, constructor_args = self._apply_constructor_args(
            declaration.constructor_args, scope
        )
        if declaration.expr is None:
            return [
                *constructor_prelude,
                VariableDeclaration(
                    declaration.name,
                    runtime_type,
                    constructor_args=constructor_args,
                    public=declaration.public,
                ),
            ]

        prelude, expr = self._apply_expression(declaration.expr, scope)
        return [
            *constructor_prelude,
            *prelude,
            VariableDeclaration(
                declaration.name, runtime_type, expr, public=declaration.public
            ),
        ]

    def _freeze_runtime_constant(
        self, value: LiteralExpression, type_ref: TypeReference
    ) -> object:
        if (
            type_ref.borrow is not None
            or type_ref.pointer_mode is not None
            or type_ref.is_slice
            or type_ref.name == 'str'
        ):
            raise CompileTimeError(
                f'Const type "{self._type_name(type_ref)}" is not fixed-layout materializable.'
            )
        if type_ref.array_size is not None:
            if not isinstance(value.value, ComptimeArrayValue):
                raise CompileTimeError('Const array initializer did not produce an array value.')
            element_type = self._element_type(type_ref)
            return FrozenArrayValue(tuple(
                self._freeze_runtime_constant(element, element_type)
                for element in value.value.elements
            ))
        if is_builtin_type(type_ref.name):
            return copy.deepcopy(value.value)
        declaration = self.types.get(type_ref.name)
        if type(declaration) is TypeDeclaration:
            if declaration.extern or any(
                (method.source_name or method.name) == 'deinit'
                for method in declaration.methods
            ):
                raise CompileTimeError(
                    f'Const type "{self._type_name(type_ref)}" owns a runtime resource.'
                )
            if not isinstance(value.value, ComptimeStructValue):
                raise CompileTimeError(
                    f'Const initializer for "{self._type_name(type_ref)}" did not produce a struct value.'
                )
            fields = []
            for field in declaration.fields:
                field_value = value.value.fields[field.name]
                fields.append((
                    field.name,
                    self._freeze_runtime_constant(field_value, field.type),
                ))
            return FrozenStructValue(type_ref.name, tuple(fields))
        if type(declaration) is EnumDeclaration:
            if not isinstance(value.value, ComptimeEnumValue):
                raise CompileTimeError(
                    'Comptime union values are not materializable in this initializer.'
                )
            variant = declaration.variants[value.value.discriminant]
            return FrozenUnionValue(
                type_ref.name,
                value.value.discriminant,
                tuple(
                    self._freeze_runtime_constant(item, parameter.type)
                    for item, parameter in zip(value.value.fields, variant.parameters)
                ),
            )
        raise CompileTimeError(
            f'Const type "{self._type_name(type_ref)}" is not fixed-layout materializable.'
        )

    def _apply_computed_type_declaration(
        self, declaration: VariableDeclaration, scope: CompileTimeScope
    ) -> list[Statement]:
        if declaration.constructor_args is not None:
            raise CompileTimeError('Computed type declarations cannot use constructor syntax.')
        if declaration.expr is None:
            raise CompileTimeError(
                f'Computed type "{declaration.source_name or declaration.name}" requires an initializer.'
            )
        if scope.contains(declaration.name):
            raise CompileTimeError(f'Computed type "{declaration.name}" is already bound.')

        target = self._type_alias_target(declaration.expr, scope)
        if target is not None:
            target.spelled = None
            self._require_alias_names_visible(declaration, declaration.expr, scope)
            scope.declare_type_alias(declaration.name, target, SpelledName(
                declaration.source_name or declaration.name,
                declaration.module_name,
                declaration.public,
            ))
            return []

        value = self._eval_comptime_expression(declaration.expr, scope)
        if type(value.value) is not ComptimeUnionType:
            if value.type == 'type' and type(value.value) is TypeReference:
                scope.declare(declaration.name, copy.deepcopy(value))
                return []
            raise CompileTimeError('A computed type initializer must produce a type.')

        generated = self._materialize_computed_union(declaration, value.value)
        self.types[declaration.name] = generated
        self._attach_concrete_implementations(generated)
        scope.declare(
            declaration.name,
            LiteralExpression(TypeReference(declaration.name, span=declaration.span), 'type'),
        )
        return [generated]

    ALIAS_PRIMITIVE_NAMES = frozenset({'str', 'c_char', 'c_void'})

    def _resolve_type_value_conversion(
        self, call: FunctionCall, scope: CompileTimeScope
    ) -> FunctionCall:
        """Spell a conversion through a comptime type value as its builtin type.

        `Int(x)` with `comptime type Int = i32` and `T(x)` with a type parameter
        bound to `i32` both convert exactly like `i32(x)`.
        """
        if not call.function_name or '.' in call.function_name:
            return call
        value = scope.get(call.function_name)
        if value is None or value.type != 'type' or type(value.value) is not TypeReference:
            return call
        target = value.value
        if (
            target.arguments or target.array_size is not None or target.is_slice
            or target.borrow is not None or target.pointer_mode is not None
            or not is_builtin_type(target.name)
        ):
            raise CompileTimeError(
                f'Type "{call.function_name}" names "{self._type_name(target)}", '
                'which has no conversion call.',
                call.span,
            )
        return FunctionCall(
            target.name, list(call.parameters), call.interface_name, span=call.span
        )

    def _type_alias_target(
        self, expression: Expression, scope: CompileTimeScope
    ) -> TypeReference | None:
        """Resolve a type-shaped binding initializer to the type it aliases.

        Returns None when the initializer is not spelled as a type, so the
        caller evaluates it as a comptime expression (for example `Union`).
        """
        if type(expression) is VariableExpression:
            name = expression.name
            existing = scope.get(name)
            if existing is not None:
                if existing.type != 'type' or type(existing.value) is not TypeReference:
                    return None
                return copy.deepcopy(existing.value)
            interface = self.interfaces.get(name)
            if interface is not None:
                raise CompileTimeError(
                    'Type alias cannot name interface '
                    f'"{getattr(interface, "source_name", None) or name}".',
                    expression.span,
                )
            declaration = self.types.get(name)
            if declaration is not None and declaration.parameters:
                raise CompileTimeError(
                    'Type alias cannot name generic type '
                    f'"{declaration.source_name or name}" without arguments.',
                    expression.span,
                )
            if name in {'void', 'type'}:
                raise CompileTimeError(f'Type alias cannot name "{name}".', expression.span)
            if declaration is None and not (
                is_builtin_type(name) or name in self.ALIAS_PRIMITIVE_NAMES
            ):
                return None
            return TypeReference(name, span=expression.span)
        if type(expression) is FunctionCall:
            declaration = self.types.get(expression.function_name)
            if expression.function_name != 'MaybeUninit' and (
                declaration is None or not declaration.parameters
            ):
                return None
            return self._apply_type_reference(
                TypeReference(
                    expression.function_name, list(expression.parameters),
                    span=expression.span,
                ),
                scope,
            )
        if type(expression) is TypeExpression:
            type_ref = expression.type_ref
            if type_ref.borrow is not None:
                raise CompileTimeError(
                    'Type alias cannot name a borrow; borrow modes belong to each use.',
                    expression.span,
                )
            if type_ref.pointer_mode is not None:
                raise CompileTimeError(
                    'Type alias cannot name a raw pointer type.', expression.span
                )
            return self._apply_type_reference(type_ref, scope)
        if type(expression) is IndexExpression:
            element = self._type_alias_target(expression.target, scope)
            if element is None:
                return None
            if element.array_size is not None or element.is_slice:
                raise CompileTimeError(
                    'Type alias cannot nest array or slice types.', expression.span
                )
            element.array_size = self._apply_array_size(expression.index, scope)
            return element
        if (
            type(expression) is SliceExpression
            and expression.start is None and expression.end is None
            and self._type_alias_target(expression.target, scope) is not None
        ):
            raise CompileTimeError(
                f'Slice types are spelled "{self._expression_label(expression.target)}[]".',
                expression.span,
            )
        return None

    def _require_alias_names_visible(
        self, declaration: VariableDeclaration, expression: object, scope: CompileTimeScope
    ) -> None:
        """Apply visibility to the names an alias spells, since uses only see the alias.

        Every named type must be visible from the alias's module, and a public
        alias may only name public types so it cannot export a private one.
        """
        alias_name = declaration.source_name or declaration.name
        for name in self._alias_initializer_type_names(expression):
            use = scope.type_alias_use(name)
            if use is not None:
                module_name, public, source_name = use.module_name, use.public, use.source_name
            else:
                named = self.types.get(name)
                if named is None:
                    continue
                module_name = named.module_name
                public = named.public
                source_name = named.source_name or name
            same_module = module_name is None or module_name == declaration.module_name
            if not same_module and not public:
                raise CompileTimeError(
                    f'Type "{source_name}" is private to module "{module_name}".',
                    declaration.span,
                )
            if declaration.public and not public:
                raise CompileTimeError(
                    f'Public type alias "{alias_name}" cannot name private type "{source_name}".',
                    declaration.span,
                )

    def _alias_initializer_type_names(self, expression: object) -> Iterable[str]:
        if type(expression) is VariableExpression:
            yield expression.name
        elif type(expression) is FunctionCall:
            yield expression.function_name
            for argument in expression.parameters:
                yield from self._alias_initializer_type_names(argument)
        elif type(expression) in {IndexExpression, SliceExpression}:
            yield from self._alias_initializer_type_names(expression.target)
        elif type(expression) is TypeExpression:
            yield from self._alias_initializer_type_names(expression.type_ref)
        elif type(expression) is TypeReference:
            yield expression.name
            for argument in expression.arguments:
                yield from self._alias_initializer_type_names(argument)

    def _attach_concrete_implementations(self, declaration: EnumDeclaration) -> None:
        for implementation in self.implementations:
            if implementation.type_name != declaration.name or implementation.parameters:
                continue
            for method in implementation.methods:
                concrete = copy.deepcopy(method)
                concrete.interface_name = implementation.interface.name
                concrete.source_name = method.source_name or method.name
                concrete.name = f'{implementation.interface.name}${method.name}'
                self._mark_implementation_calls(concrete, implementation.interface.name)
                self._replace_self_in_function(concrete, declaration.name)
                declaration.methods.append(concrete)

    def _materialize_computed_union(
        self, declaration: VariableDeclaration, descriptor: ComptimeUnionType
    ) -> EnumDeclaration:
        if not descriptor.variants:
            raise CompileTimeError('A generated union must contain at least one variant.')
        names: set[str] = set()
        variants: list[EnumVariant] = []
        for variant in descriptor.variants:
            self._validate_generated_identifier(variant.name, 'variant')
            if variant.name in names:
                raise CompileTimeError(f'Generated union has duplicate variant "{variant.name}".')
            names.add(variant.name)
            field_names: set[str] = set()
            fields: list[VariableDeclaration] = []
            for field in variant.fields:
                self._validate_generated_identifier(field.name, 'payload field')
                if field.name in field_names:
                    raise CompileTimeError(
                        f'Generated variant "{variant.name}" has duplicate field "{field.name}".'
                    )
                field_names.add(field.name)
                concrete_type = self._apply_type_reference(field.type_ref, CompileTimeScope())
                if concrete_type.borrow is not None or concrete_type.name in {'void', 'type'}:
                    raise CompileTimeError('Generated union payloads must be concrete owned values.')
                fields.append(VariableDeclaration(
                    field.name,
                    copy.deepcopy(concrete_type),
                    span=field.span,
                ))
            variants.append(EnumVariant(variant.name, fields, span=variant.span))
        return EnumDeclaration(
            declaration.name,
            variants,
            public=declaration.public,
            module_name=declaration.module_name,
            source_name=declaration.source_name or declaration.name,
            imports=list(declaration.imports),
            qualified_imports=list(declaration.qualified_imports),
            span=declaration.span,
        )

    def _validate_generated_identifier(self, name: str, role: str) -> None:
        if not name or not (name[0].isalpha() or name[0] == '_') or not all(
            char.isalnum() or char == '_' for char in name
        ):
            raise CompileTimeError(f'Generated {role} name "{name}" is not a valid Jack identifier.')
        if name in {'as', 'catch', 'comptime', 'const', 'else', 'extern', 'false', 'for', 'if',
                    'implements', 'import', 'in', 'inout', 'interface', 'match', 'module',
                    'out', 'print', 'pub', 'raise', 'raises', 'rethrow', 'return',
                    'struct', 'true', 'try', 'union', 'unsafe', 'use', 'view', 'while'}:
            raise CompileTimeError(f'Generated {role} name "{name}" is a Jack keyword.')

    def _apply_assignment(
        self, assignment: Assignment, scope: CompileTimeScope
    ) -> list[Statement]:
        if assignment.comptime:
            returned = self._eval_comptime_statement(assignment, scope)
            if returned is not None:
                raise CompileTimeError('Return is not allowed in a comptime assignment.')
            return []

        if type(assignment.name) is str:
            if scope.is_runtime_constant(assignment.name):
                raise CompileTimeError(
                    f'Cannot assign constant "{assignment.name.split(".", 1)[0]}".'
                )
            if scope.contains(assignment.name):
                raise CompileTimeError(
                    f'Assignment to comptime variable "{assignment.name}" must be marked comptime.'
                )

            if scope.contains_root(assignment.name):
                raise CompileTimeError(
                    f'Assignment to comptime value "{assignment.name}" must be marked comptime.'
                )
            target: str | Expression = assignment.name
            target_label = assignment.name
        else:
            target_prelude, target_expr = self._apply_expression(assignment.name, scope)
            if target_prelude:
                raise CompileTimeError('Function specialization inside assignment targets is not implemented yet.')
            target = target_expr
            target_label = self._expression_label(target_expr)

        prelude, expr = self._apply_expression(assignment.expr, scope)
        return [*prelude, Assignment(target, expr)]

    def _apply_if(self, statement: If, scope: CompileTimeScope) -> list[Statement]:
        if statement.comptime:
            for branch in statement.branches:
                if self._is_truthy(self._eval_comptime_expression(branch.condition, scope)):
                    return self._apply_statements(branch.body, CompileTimeScope(scope))
            if statement.else_body is not None:
                return self._apply_statements(statement.else_body, CompileTimeScope(scope))
            return []

        prelude: list[Statement] = []
        branches: list[IfBranch] = []
        for branch in statement.branches:
            condition_prelude, condition = self._apply_expression(branch.condition, scope)
            prelude.extend(condition_prelude)
            branches.append(
                IfBranch(condition, self._apply_statements(branch.body, CompileTimeScope(scope)))
            )

        else_body = None
        if statement.else_body is not None:
            else_body = self._apply_statements(statement.else_body, CompileTimeScope(scope))

        return [*prelude, If(branches, else_body)]

    def _apply_while(self, statement: While, scope: CompileTimeScope) -> list[Statement]:
        if statement.comptime:
            lowered: list[Statement] = []
            iterations = 0
            while self._is_truthy(self._eval_comptime_expression(statement.condition, scope)):
                self._check_loop_limit(iterations, 'while')
                lowered.extend(self._apply_statements(statement.body, CompileTimeScope(scope)))
                iterations += 1
            return lowered

        prelude, condition = self._apply_expression(statement.condition, scope)
        body = self._apply_statements(statement.body, CompileTimeScope(scope))
        return [*prelude, While(condition, body)]

    def _apply_for(self, statement: For, scope: CompileTimeScope) -> list[Statement]:
        if statement.comptime:
            loop_scope = CompileTimeScope(scope)
            if statement.initializer is not None:
                returned = self._eval_comptime_statement(statement.initializer, loop_scope)
                if returned is not None:
                    raise CompileTimeError('Return is not allowed in a comptime for initializer.')

            lowered: list[Statement] = []
            iterations = 0
            while self._comptime_for_condition(statement.condition, loop_scope):
                self._check_loop_limit(iterations, 'for')
                lowered.extend(self._apply_statements(statement.body, CompileTimeScope(loop_scope)))
                if statement.update is not None:
                    returned = self._eval_comptime_statement(statement.update, loop_scope)
                    if returned is not None:
                        raise CompileTimeError('Return is not allowed in a comptime for update.')
                iterations += 1
            return lowered

        loop_scope = CompileTimeScope(scope)
        initializer = self._apply_for_part(statement.initializer, loop_scope, 'initializer')
        condition = None
        prelude: list[Statement] = []
        if statement.condition is not None:
            prelude, condition = self._apply_expression(statement.condition, loop_scope)
        update = self._apply_for_part(statement.update, loop_scope, 'update')
        body = self._apply_statements(statement.body, CompileTimeScope(loop_scope))
        return [*prelude, For(initializer, condition, update, body)]

    def _apply_try(self, statement: Try, scope: CompileTimeScope) -> list[Statement]:
        if statement.comptime:
            returned = self._eval_comptime_statement(statement, scope)
            if returned is not None:
                raise CompileTimeError('Return is not allowed in a comptime try statement.')
            return []

        body = self._apply_statements(statement.body, CompileTimeScope(scope))
        catches = [
            CatchClause(
                [self._apply_type_reference(error, scope) for error in catch.error_types],
                catch.name,
                self._apply_statements(catch.body, CompileTimeScope(scope)),
                items=catch.items,
                span=catch.span,
            )
            for catch in statement.catches
        ]
        return [Try(body, catches)]

    def _apply_for_part(
        self, statement: Statement | None, scope: CompileTimeScope, label: str
    ) -> Statement | None:
        if statement is None:
            return None

        lowered = self._apply_statement(statement, scope)
        if not lowered:
            return None
        if len(lowered) != 1:
            raise CompileTimeError(f'For {label} produced multiple runtime statements.')
        return lowered[0]

    def _comptime_for_condition(
        self, condition: Expression | None, scope: CompileTimeScope
    ) -> bool:
        if condition is None:
            return True
        return self._is_truthy(self._eval_comptime_expression(condition, scope))

    def _check_loop_limit(self, iterations: int, loop_name: str) -> None:
        if iterations >= self.LOOP_ITERATION_LIMIT:
            raise CompileTimeError(
                f'Comptime {loop_name} loop exceeded {self.LOOP_ITERATION_LIMIT} iterations.'
            )

    def _apply_type_declaration(
        self, declaration: TypeDeclaration, scope: CompileTimeScope
    ) -> list[Statement]:
        if declaration.extern:
            if declaration.comptime:
                raise CompileTimeError(f'Extern type "{declaration.name}" cannot be comptime.')
            if declaration.fields or declaration.parameters or declaration.methods:
                raise CompileTimeError(f'Extern type "{declaration.name}" must be opaque.')
            return [
                TypeDeclaration(
                    declaration.name,
                    [],
                    public=declaration.public,
                    extern=True,
                    abi=declaration.abi,
                )
            ]
        if declaration.comptime:
            raise CompileTimeFeatureNotImplemented('Comptime classes/types are not implemented yet.')
        if declaration.parameters:
            return []
        self._reject_unsupported_comptime_type_features(declaration)
        return [self._runtime_type_declaration(declaration, scope)]

    def _apply_function_declaration(
        self, declaration: FunctionDeclaration, scope: CompileTimeScope
    ) -> list[Statement]:
        if declaration.extern:
            if any(parameter.comptime for parameter in declaration.parameters):
                raise CompileTimeError('Extern function parameters cannot be marked comptime.')
            if declaration.comptime:
                return []
            return [self._runtime_extern_function_declaration(declaration, scope)]

        if declaration.comptime:
            raise CompileTimeFeatureNotImplemented('Comptime functions are not implemented yet.')

        if any(parameter.comptime for parameter in declaration.parameters):
            return []

        body_scope = CompileTimeScope(scope)
        body_scope.runtime_names.update(parameter.name for parameter in declaration.parameters)
        return_type = self._apply_type_reference(declaration.return_type, body_scope)
        body = self._apply_statements(declaration.body, body_scope)
        self._validate_returns(declaration.name, return_type, body)
        return [
            FunctionDeclaration(
                declaration.name,
                [self._runtime_variable_declaration(parameter, scope) for parameter in declaration.parameters],
                body,
                return_type=return_type,
                public=declaration.public,
                raises=self._apply_raises_clause(declaration.raises, body_scope),
                raises_inferred=declaration.raises_inferred,
                unsafe=declaration.unsafe,
            )
        ]

    def _runtime_extern_function_declaration(
        self, declaration: FunctionDeclaration, scope: CompileTimeScope
    ) -> FunctionDeclaration:
        if declaration.raises_inferred:
            raise CompileTimeError(
                f'Extern function "{declaration.name}" cannot use inferred raises.'
            )
        body_scope = CompileTimeScope(scope)
        return_type = self._apply_type_reference(declaration.return_type, body_scope)
        return FunctionDeclaration(
            declaration.name,
            [self._runtime_variable_declaration(parameter, scope) for parameter in declaration.parameters],
            [],
            return_type=return_type,
            comptime=declaration.comptime,
            public=declaration.public,
            extern=True,
            abi=declaration.abi,
            raises=self._apply_raises_clause(declaration.raises, body_scope),
            unsafe=declaration.unsafe,
        )

    def _apply_print_statement(self, prt: Print, scope: CompileTimeScope) -> list[Statement]:
        if prt.comptime:
            self._eval_comptime_print(prt, scope)
            return []
        return [self._apply_print(prt, scope)]

    def _apply_print(self, prt: Print, scope: CompileTimeScope) -> Print:
        if prt.expr is not None:
            if type(prt.expr) is FormattedStringExpression:
                prelude, expr = self._apply_formatted_string_expression(prt.expr, scope)
            else:
                prelude, expr = self._apply_expression(prt.expr, scope)
            if prelude:
                raise CompileTimeError(
                    'Function specialization inside print expressions is not implemented yet.'
                )
            return Print(prt.name, expr)

        value = scope.get(prt.name)
        if value is not None:
            if self._is_comptime_struct_literal(value):
                raise CompileTimeError(
                    f'Cannot print comptime struct value "{prt.name}" at runtime; mark the print comptime or access a field instead.'
                )
            if self._is_comptime_opaque_literal(value):
                raise CompileTimeError(
                    f'Cannot print opaque comptime value "{prt.name}" at runtime; mark the print comptime or derive plain data instead.'
                )
            if self._is_comptime_array_literal(value) or self._is_comptime_borrow_literal(value):
                raise CompileTimeError(
                    f'Cannot print comptime memory value "{prt.name}" at runtime; mark the print comptime or access an element instead.'
                )
            return Print(prt.name, copy.deepcopy(value))
        if scope.contains_root(prt.name):
            raise CompileTimeError(
                f'Cannot print comptime value "{prt.name}" at runtime; mark the print comptime or access a field instead.'
            )
        return Print(prt.name)

    def _eval_comptime_print(self, prt: Print, scope: CompileTimeScope) -> None:
        if prt.expr is None:
            value = self._eval_comptime_expression(VariableExpression(prt.name), scope)
        else:
            value = self._eval_comptime_expression(prt.expr, scope)

        if self.print_handler is not None:
            formatted = self._format_comptime_value(value)
            if prt.name == '':
                self.print_handler(formatted)
            else:
                self.print_handler(f'{prt.name} = {formatted}')

    def _format_comptime_value(self, value: LiteralExpression) -> str:
        if value.type == 'type' and type(value.value) is TypeReference:
            return self._type_key(value.value)
        if is_builtin_type(value.type):
            return format_builtin_value(value.value, value.type)
        if type(value.value) is ComptimeStructValue:
            fields = ', '.join(
                f'{name} = {self._format_comptime_value(field)}'
                for name, field in value.value.fields.items()
            )
            return f'{self._type_name(value.value.type_ref)}{{{fields}}}'
        if type(value.value) is ComptimeOpaqueValue:
            return f'<opaque {self._type_name(value.value.type_ref)}>'
        if type(value.value) is ComptimeArrayValue:
            items = ', '.join(self._format_comptime_value(item) for item in value.value.elements)
            return f'[{items}]'
        if type(value.value) is ComptimeBorrowValue:
            return f'<borrow {self._type_name(value.value.type_ref)}>'
        return str(value.value)

    def _apply_expression(
        self, expression: Expression, scope: CompileTimeScope
    ) -> tuple[list[Statement], Expression]:
        try:
            prelude, lowered = self._apply_expression_inner(expression, scope)
        except CompileTimeError as err:
            self._attach_error_span(err, expression)
            raise
        if lowered.span is None:
            lowered.span = expression.span
        for statement in prelude:
            if statement.span is None:
                statement.span = expression.span
        return prelude, lowered

    def _generic_variant_expression(self, expression: Expression) -> EnumVariantExpression | None:
        member = expression.callee if isinstance(expression, FunctionCall) else expression
        if isinstance(member, MemberExpression) and isinstance(member.target, FunctionCall):
            target = member.target
            if isinstance(self.types.get(target.function_name), EnumDeclaration):
                return EnumVariantExpression(
                    TypeReference(target.function_name, target.parameters), member.member,
                    expression.parameters if isinstance(expression, FunctionCall) else None,
                    span=expression.span,
                )
        return None

    def _apply_catch_expression(
        self, expression: CatchExpression, scope: CompileTimeScope
    ) -> tuple[list[Statement], CatchExpression]:
        """The call's prelude, which only materializes comptime receivers and
        cannot raise, runs before it; an arm runs only on its error, so it
        cannot have one."""
        prelude, call = self._apply_expression(expression.call, scope)
        arms: list[CatchArm] = []
        for arm in expression.arms:
            arm_scope = CompileTimeScope(scope)
            value = None
            if arm.value is not None:
                value_prelude, value = self._apply_expression(arm.value, arm_scope)
                if value_prelude:
                    raise CompileTimeError(
                        'A catch expression arm cannot require runtime preludes.', arm.span
                    )
            arms.append(CatchArm(
                [self._apply_type_reference(error, scope) for error in arm.error_types],
                arm.name,
                self._apply_statements(arm.body, arm_scope),
                items=arm.items,
                value=value,
                span=arm.span,
            ))
        return prelude, CatchExpression(call, arms, span=expression.span)

    def _apply_expression_inner(
        self, expression: Expression, scope: CompileTimeScope
    ) -> tuple[list[Statement], Expression]:
        variant = self._generic_variant_expression(expression)
        if variant is not None:
            return self._apply_expression_inner(variant, scope)
        if isinstance(expression, MemberExpression):
            prelude, target = self._apply_expression(expression.target, scope)
            return prelude, MemberExpression(target, expression.member,
                                            member_span=expression.member_span, span=expression.span)
        if type(expression) is LiteralExpression:
            return [], copy.deepcopy(expression)
        if type(expression) is FormattedStringExpression:
            prelude, lowered = self._apply_formatted_string_expression(expression, scope)
            if type(lowered) is FormattedStringExpression:
                raise CompileTimeError(
                    'Runtime formatted strings are only supported directly in print statements.',
                    expression.span,
                )
            return prelude, lowered
        if type(expression) is StructLiteralExpression:
            return self._apply_struct_literal_expression(expression, scope)
        if type(expression) is ArrayLiteralExpression:
            prelude = []
            elements = []
            for element in expression.elements:
                element_prelude, lowered = self._apply_expression(element, scope)
                prelude.extend(element_prelude)
                elements.append(lowered)
            return prelude, ArrayLiteralExpression(elements, span=expression.span)
        if type(expression) is ArrayRepeatExpression:
            prelude, value = self._apply_expression(expression.value, scope)
            return prelude, ArrayRepeatExpression(
                value, self._apply_array_size(expression.count, scope), span=expression.span
            )
        if type(expression) is EnumVariantExpression:
            arguments = []
            prelude = []
            for argument in expression.arguments or []:
                item_prelude, item = self._apply_expression(argument, scope)
                prelude.extend(item_prelude)
                arguments.append(item)
            return prelude, EnumVariantExpression(
                self._apply_type_reference(expression.type_ref, scope),
                expression.variant_name,
                None if expression.arguments is None else arguments,
            )
        if type(expression) is CatchExpression:
            return self._apply_catch_expression(expression, scope)
        if type(expression) is Match:
            lowered = self._apply_statement(expression, scope)
            if len(lowered) != 1 or type(lowered[0]) is not Match:
                raise CompileTimeError('Invalid match expression lowering.')
            return [], lowered[0]
        if type(expression) is VariableExpression:
            if '.' in expression.name:
                root = expression.name.split('.', 1)[0]
                root_value = scope.get(root)
                if root_value is not None and root_value.type == 'type':
                    resolved = copy.deepcopy(expression)
                    resolved.name = expression.name.replace(
                        root, self._type_name(root_value.value), 1
                    )
                    return [], resolved
            value = scope.get(expression.name)
            if value is not None:
                if scope.is_runtime_constant(expression.name):
                    return [], copy.deepcopy(expression)
                if value.type == 'type':
                    raise CompileTimeError(f'Cannot use type "{expression.name}" as a runtime value.')
                # Runtime code reads the comptime value here (D14).
                _require_assigned(value, expression.name)
                if self._is_comptime_struct_literal(value):
                    raise CompileTimeError(
                        f'Cannot use comptime struct value "{expression.name}" as a runtime value; access a field instead.'
                    )
                if self._is_comptime_opaque_literal(value):
                    raise CompileTimeError(
                        f'Cannot use opaque comptime value "{expression.name}" of type "{value.type}" as a runtime value.'
                    )
                if self._is_comptime_array_literal(value) or self._is_comptime_borrow_literal(value):
                    raise CompileTimeError(
                        f'Cannot use comptime memory value "{expression.name}" of type "{value.type}" as a runtime value; access an element or call len at comptime instead.'
                    )
                return [], copy.deepcopy(value)
            return [], copy.deepcopy(expression)
        if type(expression) is UnaryExpression:
            if self._expression_has_comptime_root(expression.expr, scope):
                return [], self._eval_comptime_expression(expression, scope)
            prelude, inner = self._apply_expression(expression.expr, scope)
            return prelude, UnaryExpression(expression.operator, inner)
        if type(expression) is CompositeExpression:
            left_prelude, left = self._apply_expression(expression.left, scope)
            right_prelude, right = self._apply_expression(expression.right, scope)
            return (
                [*left_prelude, *right_prelude],
                CompositeExpression(left, right, expression.operator),
            )
        if type(expression) is FunctionCall:
            if expression.function_name == 'Layout.of':
                expression.function_name = 'layout_of'
            elif expression.function_name.endswith('$Layout.of'):
                expression.function_name = (
                    expression.function_name[:-len('$Layout.of')] + '$layout_of'
                )
            elif expression.function_name == 'Layout.array':
                expression.function_name = 'layout_array'
            elif expression.function_name.endswith('$Layout.array'):
                expression.function_name = (
                    expression.function_name[:-len('$Layout.array')] + '$layout_array'
                )
            if expression.function_name in self.TYPE_LAYOUT_QUERY_FUNCTIONS:
                return [], self._eval_comptime_layout_function_call(expression, scope)
            if (
                expression.function_name == 'len'
                and len(expression.parameters) == 1
                and self._expression_has_comptime_root(expression.parameters[0], scope)
            ):
                return [], self._eval_comptime_expression(expression, scope)
            return self._apply_function_call(expression, scope)
        if type(expression) is TypeExpression:
            raise CompileTimeError('Type expressions can only be used by sizeof and alignof.')
        if type(expression) is BorrowExpression:
            prelude, expr = self._apply_expression(expression.expr, scope)
            return prelude, BorrowExpression(expression.mode, expr)
        if type(expression) is DereferenceExpression:
            prelude, expr = self._apply_expression(expression.expr, scope)
            return prelude, DereferenceExpression(expr)
        if type(expression) is IndexExpression:
            if self._expression_has_comptime_root(expression.target, scope):
                return [], self._eval_comptime_expression(expression, scope)
            target_prelude, target = self._apply_expression(expression.target, scope)
            index_prelude, index = self._apply_expression(expression.index, scope)
            return [*target_prelude, *index_prelude], IndexExpression(target, index)
        if type(expression) is SliceExpression:
            target_prelude, target = self._apply_expression(expression.target, scope)
            prelude = list(target_prelude)
            start = None
            end = None
            if expression.start is not None:
                start_prelude, start = self._apply_expression(expression.start, scope)
                prelude.extend(start_prelude)
            if expression.end is not None:
                end_prelude, end = self._apply_expression(expression.end, scope)
                prelude.extend(end_prelude)
            return prelude, SliceExpression(target, start, end)

        raise CompileTimeError(f'Unknown expression type "{type(expression).__name__}".')

    def _apply_struct_literal_expression(
        self, expression: StructLiteralExpression, scope: CompileTimeScope
    ) -> tuple[list[Statement], Expression]:
        prelude: list[Statement] = []
        fields: list[StructLiteralField] = []
        for field in expression.fields:
            field_prelude, field_expr = self._apply_expression(field.expr, scope)
            prelude.extend(field_prelude)
            fields.append(
                StructLiteralField(field.name, field_expr, span=field.span)
            )
        return prelude, StructLiteralExpression(
            self._apply_type_reference(expression.type_ref, scope),
            fields,
        )

    def _apply_formatted_string_expression(
        self, expression: FormattedStringExpression, scope: CompileTimeScope
    ) -> tuple[list[Statement], Expression]:
        prelude: list[Statement] = []
        parts: list[object] = []
        can_fold = True

        for part in expression.parts:
            if type(part) is str:
                parts.append(part)
                continue

            part_prelude, lowered = self._apply_expression(part, scope)
            prelude.extend(part_prelude)
            parts.append(lowered)
            if type(lowered) is not LiteralExpression:
                can_fold = False

        if can_fold:
            return prelude, LiteralExpression(
                ''.join(
                    part
                    if type(part) is str
                    else self._format_comptime_value(part)
                    for part in parts
                ),
                'str',
            )

        return prelude, FormattedStringExpression(parts)

    def _apply_function_call(
        self, call: FunctionCall, scope: CompileTimeScope
    ) -> tuple[list[Statement], FunctionCall]:
        if not call.function_name:
            if not isinstance(call.callee, MemberExpression):
                raise CompileTimeError('Calling function values is not supported.', call.span)
            prelude, receiver = self._apply_expression(call.callee.target, scope)
            arguments = []
            for argument in call.parameters:
                argument_prelude, lowered = self._apply_expression_for_argument(argument, scope)
                prelude.extend(argument_prelude)
                arguments.append(lowered)
            return prelude, FunctionCall(
                MemberExpression(receiver, call.callee.member,
                                 member_span=call.callee.member_span, span=call.callee.span),
                arguments, call.interface_name, span=call.span,
            )
        if call.function_name in self.TYPE_LAYOUT_QUERY_FUNCTIONS:
            raise CompileTimeError(f'{call.function_name} must be used as an expression.')
        call = self._resolve_type_value_conversion(call, scope)
        if call.function_name.endswith('.cast'):
            if len(call.parameters) != 1 or type(call.parameters[0]) is not TypeExpression:
                raise CompileTimeError('Raw pointer cast expects one type argument.')
            return [], FunctionCall(
                call.function_name,
                [TypeExpression(self._apply_type_reference(call.parameters[0].type_ref, scope))],
            )

        declaration = self.functions.get(call.function_name)
        argument_preludes: list[Statement] = []
        arguments: list[Expression] = []
        for index, argument in enumerate(call.parameters):
            parameter = (
                declaration.parameters[index]
                if declaration is not None and index < len(declaration.parameters)
                else None
            )
            if (
                parameter is not None
                and parameter.comptime
                and parameter.type.name == 'type'
                and isinstance(argument, (VariableExpression, FunctionCall, TypeExpression, IndexExpression))
            ):
                prelude, expression = [], LiteralExpression(
                    self._eval_comptime_type_argument(argument, scope), 'type',
                )
            else:
                prelude, expression = self._apply_expression_for_argument(argument, scope)
            argument_preludes.extend(prelude)
            arguments.append(expression)

        comptime_method_call = self._apply_comptime_receiver_method_call(call, arguments, scope)
        if comptime_method_call is not None:
            receiver_prelude, receiver_call = comptime_method_call
            return [*argument_preludes, *receiver_prelude], receiver_call

        if declaration is not None and declaration.extern and declaration.comptime:
            raise CompileTimeError(
                f'Comptime extern function "{call.function_name}" cannot be called at runtime.'
            )
        if declaration is None or not any(parameter.comptime for parameter in declaration.parameters):
            self._reject_runtime_comptime_struct_literals(arguments, call.function_name)
            return argument_preludes, FunctionCall(
                call.function_name,
                arguments,
                interface_name=self._interface_for_call(call.function_name),
            )

        expected = len(declaration.parameters)
        actual = len(arguments)
        if actual != expected:
            raise CompileTimeError(
                f'Function "{call.function_name}" expects {expected} argument(s), got {actual}.'
            )

        comptime_key: list[tuple[str, object, str]] = []
        runtime_parameters: list[VariableDeclaration] = []
        runtime_arguments: list[Expression] = []
        body_scope = CompileTimeScope(scope)

        for parameter, argument in zip(declaration.parameters, arguments):
            if parameter.comptime:
                value = self._eval_comptime_argument(argument, parameter.type, body_scope)
                self._validate_constraints(parameter, value, body_scope)
                comptime_key.append((parameter.name, self._key_value(value.value), value.type))
                body_scope.declare(parameter.name, value)
            else:
                if type(argument) is LiteralExpression and (
                    self._is_comptime_struct_literal(argument)
                    or self._is_comptime_array_literal(argument)
                    or self._is_comptime_borrow_literal(argument)
                    or self._is_comptime_opaque_literal(argument)
                ):
                    raise CompileTimeError(
                        f'Runtime parameter "{parameter.name}" of function "{call.function_name}" cannot receive a comptime value.'
                    )
                runtime_parameters.append(self._runtime_variable_declaration(parameter, body_scope))
                runtime_arguments.append(argument)

        key = (call.function_name, tuple(comptime_key))
        variant_name = self.variant_names.get(key)

        if variant_name is None:
            variant_name = self._variant_name(call.function_name, key[1])
            self.variant_names[key] = variant_name
            body_scope.runtime_names.update(parameter.name for parameter in runtime_parameters)
            return_type = self._apply_type_reference(declaration.return_type, body_scope)
            previous_dispatch = self.active_interface_dispatch
            previous_constraints = self.active_type_constraints
            self.active_type_constraints = self._type_parameter_constraints(declaration.parameters)
            self.active_interface_dispatch = self._generic_interface_dispatch(declaration)
            try:
                body = self._apply_statements(declaration.body, body_scope)
            finally:
                self.active_interface_dispatch = previous_dispatch
                self.active_type_constraints = previous_constraints
            self._validate_returns(call.function_name, return_type, body)
            variant = FunctionDeclaration(
                variant_name,
                runtime_parameters,
                body,
                return_type=return_type,
                public=declaration.public,
                module_name=declaration.module_name,
                source_name=declaration.source_name,
                imports=list(declaration.imports),
                qualified_imports=list(declaration.qualified_imports),
                raises=self._apply_raises_clause(declaration.raises, body_scope),
                raises_inferred=declaration.raises_inferred,
                unsafe=declaration.unsafe,
                span=declaration.span,
            )
            if not self._comptime_key_uses_metadata(comptime_key):
                self.generated_variants.append(variant)
            self.functions[variant_name] = variant

        return argument_preludes, FunctionCall(variant_name, runtime_arguments)

    def _type_parameter_constraints(
        self, parameters: Iterable[VariableDeclaration]
    ) -> dict[str, set[str]]:
        return {
            parameter.name: {constraint.name for constraint in parameter.constraints}
            for parameter in parameters
            if parameter.comptime and parameter.type.name == 'type'
        }

    def _generic_interface_dispatch(
        self, declaration: FunctionDeclaration
    ) -> dict[str, set[str]]:
        constraints = self._type_parameter_constraints(declaration.parameters)
        return {
            parameter.name: set(constraints[parameter.type.name])
            for parameter in declaration.parameters
            if not parameter.comptime and parameter.type.name in constraints
        }

    def _interface_for_call(self, function_name: str) -> str | None:
        if '.' not in function_name:
            return None
        receiver_name, method_name = function_name.rsplit('.', 1)
        interfaces = self.active_interface_dispatch.get(receiver_name, set())
        if not interfaces:
            interfaces = self.active_interface_dispatch.get(
                receiver_name.split('.', 1)[0], set()
            )
        matches = []
        for interface_name in sorted(interfaces):
            declaration = self.interfaces.get(interface_name)
            if declaration is not None and any(
                method.name == method_name for method in declaration.methods
            ):
                matches.append(interface_name)
        if len(matches) > 1:
            raise CompileTimeError(
                f'Ambiguous constrained method "{method_name}" from interfaces '
                + ', '.join(f'"{name}"' for name in matches) + '.'
            )
        return matches[0] if matches else None

    def _apply_comptime_receiver_method_call(
        self, call: FunctionCall, arguments: list[Expression], scope: CompileTimeScope
    ) -> tuple[list[Statement], FunctionCall] | None:
        if '.' not in call.function_name:
            return None

        receiver_name, method_name = call.function_name.rsplit('.', 1)
        if scope.is_runtime_constant(receiver_name.split('.', 1)[0]):
            return None
        receiver = scope.get(receiver_name)
        if receiver is None:
            return None
        if receiver.type == 'type' and type(receiver.value) is TypeReference:
            call.function_name = f'{self._type_name(receiver.value)}.{method_name}'
            return None
        if not self._is_comptime_struct_literal(receiver):
            raise CompileTimeError(
                f'Comptime value "{receiver_name}" cannot be used as a method receiver.'
            )

        return self._lower_comptime_receiver_method_call(
            receiver_name, receiver, method_name, arguments, scope
        )

    def _lower_comptime_receiver_method_call(
        self,
        receiver_name: str,
        receiver: LiteralExpression,
        method_name: str,
        arguments: list[Expression],
        scope: CompileTimeScope,
    ) -> tuple[list[Statement], FunctionCall]:
        receiver_value = self._comptime_struct_value(receiver, receiver_name)
        receiver_type_name = self._type_name(receiver_value.type_ref)
        type_decl = self._type_declaration_for(receiver_value.type_ref)
        method = self._method_declaration_for(type_decl, method_name)

        expected = len(method.parameters)
        actual = len(arguments)
        if actual != expected:
            raise CompileTimeError(
                f'Method "{receiver_type_name}.{method_name}" expects {expected} argument(s), got {actual}.'
            )

        if any(parameter.comptime for parameter in method.parameters):
            raise CompileTimeFeatureNotImplemented(
                'Comptime method parameters are not implemented yet.'
            )
        self._reject_runtime_comptime_struct_literals(
            arguments, f'{receiver_type_name}.{method_name}'
        )

        method_scope = CompileTimeScope(scope)
        method_scope.declare('self', copy.deepcopy(receiver))
        for parameter in method.parameters:
            self._runtime_variable_declaration(parameter, method_scope)

        runtime_receiver_name = self._next_synthetic_name(f'{receiver_name}$runtime')
        prelude = self._materialize_comptime_struct_value(
            runtime_receiver_name, receiver_value, source_name=receiver_name
        )
        return prelude, FunctionCall(
            f'{runtime_receiver_name}.{method_name}',
            copy.deepcopy(arguments),
        )

    def _materialize_comptime_struct_value(
        self, name: str, value: ComptimeStructValue, source_name: str | None = None
    ) -> list[Statement]:
        statements: list[Statement] = [
            VariableDeclaration(name, copy.deepcopy(value.type_ref))
        ]
        statements.extend(self._materialize_comptime_struct_fields(name, value))
        return statements

    def _materialize_comptime_struct_fields(
        self, root_name: str, value: ComptimeStructValue
    ) -> list[Statement]:
        statements: list[Statement] = []
        for field_name, field_value in value.fields.items():
            field_path = f'{root_name}.{field_name}'
            if type(field_value.value) is ComptimeStructValue:
                statements.extend(
                    self._materialize_comptime_struct_fields(field_path, field_value.value)
                )
            elif field_value.type == 'type':
                raise CompileTimeError(
                    f'Cannot materialize type field "{field_path}" as a runtime value.'
                )
            elif type(field_value.value) is ComptimeOpaqueValue:
                raise CompileTimeError(
                    f'Cannot materialize opaque comptime field "{field_path}" of type "{field_value.type}" as a runtime value.'
                )
            elif type(field_value.value) in {ComptimeArrayValue, ComptimeBorrowValue}:
                raise CompileTimeError(
                    f'Cannot materialize comptime memory field "{field_path}" of type "{field_value.type}" as a runtime value.'
                )
            else:
                statements.append(Assignment(field_path, copy.deepcopy(field_value)))
        return statements

    def _next_synthetic_name(self, base_name: str) -> str:
        self.synthetic_counter += 1
        return f'{base_name}${self.synthetic_counter}'

    def _apply_raises_clause(
        self, raises: Iterable[TypeReference], scope: CompileTimeScope
    ) -> list[TypeReference]:
        return [copy.deepcopy(error) for error in raises]

    def _apply_type_reference(self, type_ref: TypeReference, scope: CompileTimeScope) -> TypeReference:
        if not type_ref.arguments and type_ref.array_size is None:
            value = scope.get(type_ref.name)
            declaration = self.types.get(type_ref.name)
            if value is None and (
                declaration is None or not declaration.parameters
            ):
                return TypeReference(
                    type_ref.name,
                    is_slice=type_ref.is_slice,
                    borrow=type_ref.borrow,
                    pointer_mode=type_ref.pointer_mode,
                    nullable=type_ref.nullable,
                    span=type_ref.span,
                    spelled=type_ref.spelled,
                )
        base_ref = TypeReference(type_ref.name, copy.deepcopy(type_ref.arguments))
        if base_ref.arguments:
            lowered = self._apply_generic_type_reference(base_ref, scope)
        else:
            value = scope.get(base_ref.name)
            if value is not None and value.type == 'type':
                lowered = copy.deepcopy(value.value)
                lowered.spelled = self._binding_spelling(base_ref.name, scope)
            else:
                declaration = self.types.get(base_ref.name)
                if declaration is not None and declaration.parameters:
                    raise CompileTimeError(
                        f'Generic type "{base_ref.name}" requires comptime arguments.'
                    )
                lowered = copy.deepcopy(base_ref)
                lowered.spelled = type_ref.spelled

        if type_ref.array_size is not None or type_ref.is_slice:
            if lowered.array_size is not None or lowered.is_slice:
                raise CompileTimeError(
                    f'Type "{type_ref.name}" already names an array or slice type; '
                    'nested array and slice types are not supported.',
                    type_ref.span,
                )
            lowered.array_size = self._apply_array_size(type_ref.array_size, scope)
            lowered.is_slice = type_ref.is_slice
        lowered.borrow = type_ref.borrow
        lowered.pointer_mode = type_ref.pointer_mode
        lowered.nullable = type_ref.nullable
        lowered.span = type_ref.span
        return lowered

    def _apply_generic_type_reference(
        self, type_ref: TypeReference, scope: CompileTimeScope
    ) -> TypeReference:
        if type_ref.name == 'MaybeUninit':
            if len(type_ref.arguments) != 1:
                raise CompileTimeError(
                    f'MaybeUninit expects 1 type argument, got {len(type_ref.arguments)}.'
                )
            value = self._eval_comptime_argument(
                type_ref.arguments[0], TypeReference('type'), scope
            )
            if value.type != 'type' or type(value.value) is not TypeReference:
                raise CompileTimeError('MaybeUninit requires a type argument.')
            element = self._apply_type_reference(value.value, scope)
            if self._type_name(element) in {'void', 'type', 'c_void'}:
                raise CompileTimeError(
                    f'MaybeUninit cannot contain "{self._type_name(element)}".'
                )
            spelled = self._spelled_names(element)
            key = (
                'MaybeUninit',
                (('T', self._key_value(element), 'type'),),
            )
            variant_name = self.type_variant_names.get(key)
            if variant_name is None:
                variant_name = self._variant_name('MaybeUninit', key[1])
                self.type_variant_names[key] = variant_name
                generated_type = TypeDeclaration(
                    variant_name,
                    [],
                    language_item='MaybeUninit',
                    language_item_type=copy.deepcopy(element),
                    public=True,
                    source_name='MaybeUninit',
                    span=type_ref.span,
                )
                if self._type_name(element) not in {'UnionVariant', 'UnionField'}:
                    self.generated_types.append(generated_type)
                self.types[variant_name] = generated_type
            return TypeReference(variant_name, span=type_ref.span, spelled=spelled)
        declaration = self.types.get(type_ref.name)
        if declaration is None:
            raise CompileTimeError(f'Unknown generic type "{type_ref.name}".')
        if not declaration.parameters:
            raise CompileTimeError(f'Type "{type_ref.name}" does not take comptime arguments.')
        if len(type_ref.arguments) != len(declaration.parameters):
            raise CompileTimeError(
                f'Type "{type_ref.name}" expects {len(declaration.parameters)} argument(s), got {len(type_ref.arguments)}.'
            )

        field_scope = CompileTimeScope(scope)
        comptime_key: list[tuple[str, object, str]] = []
        spelled = [SpelledName(
            declaration.source_name or type_ref.name, declaration.module_name, declaration.public,
        )]
        for parameter, argument in zip(declaration.parameters, type_ref.arguments):
            if not parameter.comptime:
                raise CompileTimeFeatureNotImplemented('Runtime type parameters are not implemented yet.')
            value = self._eval_comptime_argument(argument, parameter.type, field_scope)
            if value.type == 'type' and type(value.value) is TypeReference:
                spelled.extend(self._spelled_names(value.value))
            self._validate_constraints(parameter, value, field_scope)
            comptime_key.append((parameter.name, self._key_value(value.value), value.type))
            field_scope.declare(parameter.name, value)

        key = (type_ref.name, tuple(comptime_key))
        variant_name = self.type_variant_names.get(key)
        if variant_name is None:
            variant_name = self._variant_name(type_ref.name, key[1])
            self.type_variant_names[key] = variant_name
            self._reject_unsupported_comptime_type_features(declaration)
            fields = [
                self._runtime_variable_declaration(field, field_scope)
                for field in getattr(declaration, 'fields', [])
            ]
            variants = [
                EnumVariant(
                    variant.name,
                    [
                        self._runtime_variable_declaration(parameter, field_scope)
                        for parameter in variant.parameters
                    ],
                    span=variant.span,
                )
                for variant in getattr(declaration, 'variants', [])
            ]
            constraints = self._type_parameter_constraints(declaration.parameters)
            field_dispatch = {
                f'self.{field.name}': set(constraints[field.type.name])
                for field in getattr(declaration, 'fields', [])
                if field.type.name in constraints
            }
            previous_dispatch = self.active_interface_dispatch
            self.active_interface_dispatch = field_dispatch
            try:
                methods = [
                    self._runtime_method_declaration(
                        method,
                        field_scope,
                        owner_type=TypeReference(variant_name),
                        owner_source_name=declaration.name,
                        type_constraints=constraints,
                    )
                    for method in declaration.methods
                ]
            finally:
                self.active_interface_dispatch = previous_dispatch
            for implementation in self.implementations:
                if implementation.type_name != declaration.name:
                    continue
                for method in implementation.methods:
                    concrete = copy.deepcopy(method)
                    concrete.interface_name = implementation.interface.name
                    concrete.source_name = method.source_name or method.name
                    concrete.name = f'{implementation.interface.name}${method.name}'
                    self._mark_implementation_calls(
                        concrete, implementation.interface.name
                    )
                    self._replace_self_in_function(concrete, variant_name)
                    implementation_constraints = {
                        **constraints,
                        **self._type_parameter_constraints(implementation.parameters),
                    }
                    previous_dispatch = self.active_interface_dispatch
                    self.active_interface_dispatch = field_dispatch
                    try:
                        methods.append(self._runtime_method_declaration(
                            concrete,
                            field_scope,
                            owner_type=TypeReference(variant_name),
                            owner_source_name=declaration.name,
                            type_constraints=implementation_constraints,
                        ))
                    finally:
                        self.active_interface_dispatch = previous_dispatch
            common = dict(
                methods=methods,
                public=declaration.public,
                module_name=declaration.module_name,
                source_name=declaration.source_name,
                imports=self._specialization_imports(
                    declaration,
                    [
                        parameter
                        for variant in variants
                        for parameter in variant.parameters
                    ] if type(declaration) is EnumDeclaration else fields,
                    methods,
                ),
                qualified_imports=list(declaration.qualified_imports),
                span=declaration.span,
            )
            if type(declaration) is EnumDeclaration:
                generated_type = EnumDeclaration(
                    variant_name,
                    variants,
                    **common,
                )
            else:
                generated_type = TypeDeclaration(
                    variant_name,
                    fields,
                    **common,
                )
            comptime_only = self._comptime_key_uses_metadata(comptime_key)
            if not comptime_only:
                self.generated_types.append(generated_type)
            self.types[variant_name] = generated_type

        return TypeReference(variant_name, span=type_ref.span, spelled=tuple(spelled))

    def _comptime_key_uses_metadata(
        self, key: Iterable[tuple[str, object, str]]
    ) -> bool:
        return any(
            value in {'UnionVariant', 'UnionField'}
            for _, value, value_type in key
            if value_type == 'type'
        )

    def _specialization_imports(
        self,
        declaration: TypeDeclaration,
        fields: list[VariableDeclaration],
        methods: list[FunctionDeclaration],
    ) -> list[ImportBinding]:
        imports = copy.deepcopy(declaration.imports)
        existing = {(binding.module_name, binding.symbols and tuple(binding.symbols)) for binding in imports}

        def add(type_ref: TypeReference | None) -> None:
            if type_ref is None:
                return
            candidate = self.types.get(type_ref.name)
            if candidate is not None and candidate.module_name not in {None, declaration.module_name}:
                symbol = candidate.source_name or candidate.name
                key = (candidate.module_name, (symbol,))
                if key not in existing:
                    imports.append(ImportBinding(candidate.module_name, symbols=[symbol]))
                    existing.add(key)
            for argument in type_ref.arguments:
                add(argument)

        for field in fields:
            add(field.type)
        for method in methods:
            add(method.return_type)
            add(method.self_parameter.type if method.self_parameter is not None else None)
            for parameter in method.parameters:
                add(parameter.type)
            for error_type in method.raises:
                add(error_type)
        return imports

    def _validate_constraints(
        self,
        parameter: VariableDeclaration,
        value: LiteralExpression,
        scope: CompileTimeScope,
    ) -> None:
        if not parameter.constraints:
            return
        if value.type != 'type' or type(value.value) is not TypeReference:
            raise CompileTimeError(
                f'Constraints on "{parameter.name}" require a type argument.'
            )
        concrete = self._apply_type_reference(value.value, scope)
        for constraint in parameter.constraints:
            constraint_ref = self._apply_type_reference(constraint, scope)
            if not self._type_satisfies_constraint(concrete, constraint_ref.name):
                raise CompileTimeError(
                    f'Type "{self._type_name(concrete)}" does not implement '
                    f'"{constraint_ref.name}" required by "{parameter.name}".'
                )

    def _type_satisfies_constraint(self, type_ref: TypeReference, interface: str) -> bool:
        name = self._type_name(type_ref)
        declaration = self.types.get(name)
        source_name = (
            (declaration.source_name or self._generic_source_name(name))
            if declaration is not None else name
        )
        if any(
            implementation.interface.name == interface
            and implementation.type_name in {
                name,
                source_name,
                self._generic_source_name(name),
            }
            for implementation in self.implementations
        ):
            return True
        return False

    def _generic_source_name(self, concrete_name: str) -> str:
        return concrete_name.split('$comptime$', 1)[0]

    def _apply_array_size(
        self, expression: Expression | None, scope: CompileTimeScope
    ) -> Expression | None:
        if expression is None:
            return None
        if self._expression_has_comptime_root(expression, scope, constants=True):
            lowered = self._eval_comptime_expression(expression, scope)
        else:
            prelude, lowered = self._apply_expression(expression, scope)
            if prelude:
                raise CompileTimeError('Function specialization inside array sizes is not implemented yet.')
        if type(lowered) is LiteralExpression and type(lowered.value) is int and lowered.value < 0:
            raise CompileTimeError(f'Array size must be non-negative, got {lowered.value}.')
        return lowered

    def _eval_comptime_argument(
        self, argument: object, expected_type: TypeReference, scope: CompileTimeScope,
    ) -> LiteralExpression:
        if self._is_type_type(expected_type):
            return LiteralExpression(self._eval_comptime_type_argument(argument, scope), 'type')
        expression = self._argument_as_expression(argument)
        if expected_type.borrow is not None:
            if type(expression) is BorrowExpression:
                raise CompileTimeError(
                    'Call arguments do not accept explicit borrow markers; '
                    'the parameter determines its passing behavior.'
                )
            if type(expression) is FunctionCall:
                returned = self._eval_comptime_expression(expression, scope)
                if type(returned.value) is ComptimeBorrowValue:
                    runtime_type = self._apply_type_reference(expected_type, scope)
                    return LiteralExpression(
                        returned.value.as_type(runtime_type),
                        self._type_name(runtime_type),
                    )
            expression = BorrowExpression(expected_type.borrow, expression)
        previous = self.executor.assigning_borrow
        self.executor.assigning_borrow = (
            type(expression) is BorrowExpression and borrow_assigns_referent(expected_type)
        )
        try:
            value = self._eval_comptime_expression(expression, scope)
        finally:
            self.executor.assigning_borrow = previous
        runtime_type = self._apply_type_reference(expected_type, scope)
        return LiteralExpression(
            self._cast_comptime(value.value, runtime_type, source_type=value.type),
            self._type_name(runtime_type),
        )

    def _eval_comptime_type_argument(self, argument: object, scope: CompileTimeScope) -> TypeReference:
        if isinstance(argument, TypeExpression):
            return self._apply_type_reference(argument.type_ref, scope)
        if isinstance(argument, IndexExpression):
            element = self._eval_comptime_type_argument(argument.target, scope)
            element.array_size = copy.deepcopy(argument.index)
            return self._apply_type_reference(element, scope)
        if (
            type(argument) is LiteralExpression
            and argument.type == 'type'
            and type(argument.value) is TypeReference
        ):
            return self._apply_type_reference(argument.value, scope)
        if type(argument) is TypeReference:
            return self._apply_type_reference(argument, scope)
        if type(argument) is FunctionCall:
            return self._apply_type_reference(
                TypeReference(argument.function_name, list(argument.parameters)), scope
            )
        if type(argument) is VariableExpression:
            value = scope.get(argument.name)
            if value is not None and value.type == 'type':
                resolved = copy.deepcopy(value.value)
                resolved.spelled = self._binding_spelling(argument.name, scope)
                return resolved
            return TypeReference(argument.name)
        raise CompileTimeError(f'Expected type argument, got {type(argument).__name__}.')

    def _binding_spelling(self, name: str, scope: CompileTimeScope) -> tuple[SpelledName, ...]:
        """What a type spelled through a binding names: the alias, or nothing for a parameter."""
        use = scope.type_alias_use(name)
        return () if use is None else (use,)

    def _spelled_names(self, type_ref: TypeReference) -> tuple[SpelledName, ...]:
        """The declared names a resolved type reference was spelled with."""
        if type_ref.spelled is not None:
            return type_ref.spelled
        declaration = self.types.get(type_ref.name)
        if declaration is None:
            return ()
        return (SpelledName(
            declaration.source_name or type_ref.name, declaration.module_name, declaration.public,
        ),)

    def _argument_as_expression(self, argument: object) -> Expression:
        if isinstance(argument, Expression):
            return argument
        if type(argument) is TypeReference and not argument.arguments:
            return VariableExpression(argument.name)
        raise CompileTimeError(f'Expected value argument, got {type(argument).__name__}.')

    def _eval_comptime_expression(
        self, expression: Expression, scope: CompileTimeScope
    ) -> LiteralExpression:
        return self.executor._eval_expression(expression, scope)

    def _eval_comptime_function_call(
        self, call: FunctionCall, scope: CompileTimeScope
    ) -> LiteralExpression:
        call = self._resolve_type_value_conversion(call, scope)
        if call.function_name == 'Union':
            return self._eval_comptime_union_constructor(call, scope)
        if call.function_name in {'variant', 'field'}:
            return self._eval_comptime_union_metadata(call, scope)
        if call.function_name in self.TYPE_LAYOUT_QUERY_FUNCTIONS:
            return self._eval_comptime_layout_function_call(call, scope)
        if call.function_name == 'len':
            return self._eval_comptime_len_function_call(call, scope)
        if is_builtin_type(call.function_name):
            return self._eval_comptime_builtin_conversion(call, scope)
        if '.' in call.function_name:
            type_name, variant_name = call.function_name.rsplit('.', 1)
            declaration = self.types.get(type_name)
            if isinstance(declaration, EnumDeclaration) and any(
                variant.name == variant_name for variant in declaration.variants
            ):
                return self.executor._eval_enum_variant(
                    EnumVariantExpression(
                        TypeReference(type_name), variant_name, list(call.parameters)
                    ),
                    scope,
                )

        declaration = self.functions.get(call.function_name)
        if declaration is None:
            raise CompileTimeError(f'Unknown function "{call.function_name}".')
        source_name = declaration.source_name or declaration.name
        if source_name in {
            'open_read', 'create', 'open_append', 'open_read_write', 'close',
            'read_to_string', 'finish_string', 'metadata', 'write_stdout',
            'write_stderr', 'flush_stdout', 'flush_stderr',
        }:
            return self._eval_comptime_standard_function(
                source_name, declaration, call, scope
            )
        if declaration.extern:
            return self._eval_comptime_extern_function_call(declaration, call, scope)
        if declaration.comptime:
            raise CompileTimeFeatureNotImplemented('Comptime functions are not implemented yet.')

        expected = len(declaration.parameters)
        actual = len(call.parameters)
        if actual != expected:
            raise CompileTimeError(
                f'Function "{call.function_name}" expects {expected} argument(s), got {actual}.'
            )

        function_scope = CompileTimeScope(scope)
        for parameter, argument in zip(declaration.parameters, call.parameters):
            value = self._eval_comptime_argument(argument, parameter.type, function_scope)
            function_scope.declare(parameter.name, value)

        return_type = self._apply_type_reference(declaration.return_type, function_scope)
        try:
            returned = self._eval_comptime_statements(declaration.body, function_scope)
        except ComptimeArmReturn as arm_return:
            returned = arm_return.value
        except ComptimeRaisedError as err:
            # An error the function does not list, fatal in its module, cannot
            # be caught further up (D22): at comptime it is a compile error.
            listed = {self._type_name(error) for error in declaration.raises}
            if err.type_name not in listed and err.type_name in self.fatal_errors.get(
                declaration.module_name, ()
            ):
                raise CompileTimeError(
                    f'Fatal error "{err.type_name.rsplit("$", 1)[-1]}" in function '
                    f'"{(declaration.source_name or declaration.name).rsplit("$", 1)[-1]}".',
                    call.span,
                ) from err
            raise
        self._require_out_parameters_assigned(declaration.parameters, function_scope)
        if returned is None:
            if self._is_void_type(return_type):
                return LiteralExpression(None, 'void')
            raise CompileTimeError(
                f'Comptime function call "{call.function_name}" did not return a value.'
            )
        return LiteralExpression(
            self._cast_comptime(returned.value, return_type, source_type=returned.type),
            self._type_name(return_type),
        )

    def _eval_comptime_standard_function(
        self,
        source_name: str,
        declaration: FunctionDeclaration,
        call: FunctionCall,
        scope: CompileTimeScope,
    ) -> LiteralExpression:
        call_scope = CompileTimeScope(scope)
        for parameter, argument in zip(declaration.parameters, call.parameters):
            if parameter.comptime and self._is_type_type(parameter.type):
                call_scope.declare(
                    parameter.name,
                    LiteralExpression(
                        self._eval_comptime_type_argument(argument, call_scope), 'type'
                    ),
                )
            else:
                call_scope.declare(
                    parameter.name,
                    self._eval_comptime_argument(argument, parameter.type, call_scope),
                )
        if source_name in {
            'create', 'open_append', 'open_read_write', 'write_stdout',
            'write_stderr', 'flush_stdout', 'flush_stderr',
        }:
            raise CompileTimeError(
                f'Read-only comptime IO rejects "{source_name}".'
            )
        if source_name == 'open_read':
            if not self.effects.allow_host_io:
                raise CompileTimeError('Comptime host IO deferred during live analysis.')
            if len(call.parameters) != 1:
                raise CompileTimeError('open_read expects one path.')
            path_value = call_scope.get(declaration.parameters[0].name)
            assert path_value is not None
            if path_value.type != 'str' or not isinstance(path_value.value, str):
                raise CompileTimeError('open_read path must be str.')
            path = Path(path_value.value).resolve()
            try:
                data = path.read_bytes()
            except OSError as err:
                self._raise_comptime_io_error(err.errno or 5)
            self.effects.record_read(path, data)
            result_type = self._apply_type_reference(declaration.return_type, call_scope)
            return LiteralExpression(
                ComptimeFileValue(result_type, path, data),
                self._type_name(result_type),
            )
        if source_name == 'close':
            file_value = self._find_comptime_scope_value(call_scope, ComptimeFileValue)
            if file_value is None:
                raise CompileTimeError('close expects a comptime File.')
            file_value.open = False
            return LiteralExpression(None, 'void')
        if source_name == 'read_to_string':
            file_value = self._find_comptime_scope_value(call_scope, ComptimeFileValue)
            if file_value is None or not file_value.open:
                raise CompileTimeError('read_to_string expects an open comptime File.')
            payload = file_value.data[file_value.position:]
            try:
                payload.decode('utf-8')
            except UnicodeDecodeError as err:
                self._raise_comptime_utf8_error(err.start)
            file_value.position = len(file_value.data)
            result_type = self._apply_type_reference(declaration.return_type, call_scope)
            return LiteralExpression(
                ComptimeStringValue(result_type, payload),
                self._type_name(result_type),
            )
        if source_name == 'finish_string':
            builder = self._find_comptime_scope_value(
                call_scope, ComptimeStringBuilderValue
            )
            if builder is None:
                raise CompileTimeError('finish_string expects a comptime StringBuilder.')
            payload = bytes(builder.data)
            try:
                payload.decode('utf-8')
            except UnicodeDecodeError as err:
                self._raise_comptime_utf8_error(err.start)
            result_type = self._apply_type_reference(declaration.return_type, call_scope)
            return LiteralExpression(
                ComptimeStringValue(result_type, payload),
                self._type_name(result_type),
            )
        if source_name == 'metadata':
            path_value = call_scope.get(declaration.parameters[0].name)
            assert path_value is not None
            path = Path(str(path_value.value)).resolve()
            try:
                stat = path.stat()
            except OSError as err:
                self._raise_comptime_io_error(err.errno or 5)
            result_type = self._apply_type_reference(declaration.return_type, call_scope)
            return LiteralExpression(
                ComptimeStructValue(result_type, {
                    'size': LiteralExpression(stat.st_size, 'usize'),
                    'is_file': LiteralExpression(path.is_file(), 'bool'),
                    'is_directory': LiteralExpression(path.is_dir(), 'bool'),
                }),
                self._type_name(result_type),
            )
        raise CompileTimeError(f'Unsupported comptime standard function "{source_name}".')

    def _find_comptime_scope_value(self, scope, expected_type):
        for value in scope.variables.values():
            candidate = value.value
            if type(candidate) is ComptimeBorrowValue and candidate.cell is not None:
                candidate = candidate.cell.value
            if type(candidate) is expected_type:
                return candidate
        return None

    def _raise_comptime_io_error(self, code: int) -> None:
        payload = LiteralExpression(
            ComptimeStructValue(
                TypeReference('IoError'), {'code': LiteralExpression(code, 'i32')}
            ),
            'IoError',
        )
        raise ComptimeRaisedError('IoError', payload)

    def _raise_comptime_utf8_error(self, offset: int) -> None:
        payload = LiteralExpression(
            ComptimeStructValue(
                TypeReference('Utf8Error'),
                {'offset': LiteralExpression(offset, 'usize')},
            ),
            'Utf8Error',
        )
        raise ComptimeRaisedError('Utf8Error', payload)

    def _eval_comptime_union_constructor(
        self, call: FunctionCall, scope: CompileTimeScope
    ) -> LiteralExpression:
        if len(call.parameters) != 1:
            raise CompileTimeError(f'Union expects 1 slice argument, got {len(call.parameters)}.')
        value = self._eval_comptime_expression(call.parameters[0], scope)
        if type(value.value) is not ComptimeBorrowValue or value.value.array is None:
            raise CompileTimeError('Union expects an immutable comptime slice.')
        if value.value.mutable:
            # Mutable storage may be viewed immutably; the produced descriptor owns its metadata.
            pass
        variants: list[ComptimeUnionVariant] = []
        for index in range(value.value.window_length()):
            item = value.value.element_cell(index)
            if isinstance(item.value, str):
                variants.append(ComptimeUnionVariant(item.value, span=item.span))
            elif type(item.value) is ComptimeUnionVariant:
                variants.append(copy.deepcopy(item.value))
            else:
                raise CompileTimeError(
                    'Union expects a slice of str or UnionVariant values.'
                )
        return LiteralExpression(
            ComptimeUnionType(tuple(variants), span=call.span),
            'type',
            span=call.span,
        )

    def _eval_comptime_union_metadata(
        self, call: FunctionCall, scope: CompileTimeScope
    ) -> LiteralExpression:
        if call.function_name == 'field':
            if len(call.parameters) != 2:
                raise CompileTimeError(
                    f'{call.function_name} expects a name and a type.'
                )
            name = self._eval_comptime_expression(call.parameters[0], scope)
            if name.type != 'str' or not isinstance(name.value, str):
                raise CompileTimeError(f'{call.function_name} field name must be str.')
            type_ref = self._eval_comptime_type_argument(call.parameters[1], scope)
            return LiteralExpression(
                ComptimeUnionField(
                    name.value,
                    copy.deepcopy(type_ref),
                    call.span,
                ),
                'UnionField',
                span=call.span,
            )

        if not call.parameters:
            raise CompileTimeError('variant expects at least a name.')
        name = self._eval_comptime_expression(call.parameters[0], scope)
        if name.type != 'str' or not isinstance(name.value, str):
            raise CompileTimeError('variant name must be str.')
        fields: list[ComptimeUnionField] = []
        for expression in call.parameters[1:]:
            field_value = self._eval_comptime_expression(expression, scope)
            if type(field_value.value) is not ComptimeUnionField:
                raise CompileTimeError('variant payload arguments must be field metadata.')
            fields.append(copy.deepcopy(field_value.value))
        return LiteralExpression(
            ComptimeUnionVariant(name.value, tuple(fields), call.span),
            'UnionVariant',
            span=call.span,
        )

    def _eval_comptime_layout_function_call(
        self, call: FunctionCall, scope: CompileTimeScope
    ) -> LiteralExpression:
        if len(call.parameters) != 1:
            raise CompileTimeError(
                f'{call.function_name} expects 1 type argument, got {len(call.parameters)}.'
            )
        parameter = call.parameters[0]
        if type(parameter) is not TypeExpression:
            raise CompileTimeError(f'{call.function_name} expects a type argument.')

        type_ref = self._apply_type_reference(parameter.type_ref, scope)
        layout = self._layout_of_type(type_ref, scope)
        if call.function_name == 'sizeof':
            return LiteralExpression(layout.size, 'usize')
        if call.function_name == 'alignof':
            return LiteralExpression(layout.align, 'usize')
        raise CompileTimeError(f'Unknown layout query "{call.function_name}".')

    def _eval_comptime_len_function_call(
        self, call: FunctionCall, scope: CompileTimeScope
    ) -> LiteralExpression:
        if len(call.parameters) != 1:
            raise CompileTimeError(f'len expects 1 argument, got {len(call.parameters)}.')
        value = self._eval_comptime_expression(call.parameters[0], scope)
        if type(value.value) is ComptimeArrayValue:
            return LiteralExpression(len(value.value.elements), 'usize')
        if type(value.value) is ComptimeBorrowValue:
            return LiteralExpression(value.value.window_length(), 'usize')
        if isinstance(value.value, str):
            return LiteralExpression(len(value.value.encode('utf-8')), 'usize')
        raise CompileTimeError(
            f'len expects a comptime array, slice, or str, got "{value.type}".'
        )

    def _eval_comptime_extern_function_call(
        self, declaration: FunctionDeclaration, call: FunctionCall, scope: CompileTimeScope
    ) -> LiteralExpression:
        if (declaration.source_name or declaration.name) == 'jack_str_byte':
            if len(call.parameters) != 2:
                raise CompileTimeError('jack_str_byte expects two arguments.')
            text = self._eval_comptime_expression(call.parameters[0], scope)
            index = self._eval_comptime_expression(call.parameters[1], scope)
            if not isinstance(text.value, str):
                raise CompileTimeError('jack_str_byte expects a comptime str.')
            data = text.value.encode('utf-8')
            offset = int(index.value)
            if offset < 0 or offset >= len(data):
                raise CompileTimeError('jack_str_byte index is out of bounds.')
            return LiteralExpression(data[offset], 'u8')
        handler = self.comptime_externs.get(declaration.name)
        if not declaration.comptime:
            if declaration.abi != 'c':
                raise CompileTimeError(
                    f'Extern function "{declaration.name}" cannot be called at comptime; mark it comptime extern and provide a host binding.'
                )
            if handler is None:
                raise CompileTimeError(
                    f'Extern function "{declaration.name}" cannot be called at comptime without a registered C host binding.'
                )

        if handler is None:
            raise CompileTimeError(
                f'No comptime extern binding registered for "{declaration.name}".'
            )

        expected = len(declaration.parameters)
        actual = len(call.parameters)
        if actual != expected:
            raise CompileTimeError(
                f'Function "{call.function_name}" expects {expected} argument(s), got {actual}.'
            )

        values: list[LiteralExpression] = []
        call_scope = CompileTimeScope(scope)
        for parameter, argument in zip(declaration.parameters, call.parameters):
            value = self._eval_comptime_argument(argument, parameter.type, call_scope)
            call_scope.declare(parameter.name, value)
            values.append(value)

        try:
            result = handler(*(self._comptime_extern_argument(value) for value in values))
        except Exception as err:
            raise CompileTimeError(
                f'Comptime extern function "{declaration.name}" failed: {err}'
            ) from err

        return_type = self._apply_type_reference(declaration.return_type, call_scope)
        if self._is_void_type(return_type):
            if result is not None:
                raise CompileTimeError(
                    f'Comptime extern function "{declaration.name}" returned a value for void.'
                )
            return LiteralExpression(None, 'void')
        return LiteralExpression(
            self._cast_comptime(result, return_type),
            self._type_name(return_type),
        )

    def _comptime_extern_argument(self, value: LiteralExpression) -> object:
        if type(value.value) is ComptimeOpaqueValue:
            return value.value.value
        if type(value.value) is ComptimeBorrowValue:
            target: object = value.value
            seen: set[int] = set()
            while type(target) is ComptimeBorrowValue and target.cell is not None:
                if id(target) in seen:
                    break
                seen.add(id(target))
                target = target.cell.value
            if type(target) is ComptimeOpaqueValue:
                return target.value
        return value.value

    def _eval_comptime_builtin_conversion(
        self, call: FunctionCall, scope: CompileTimeScope
    ) -> LiteralExpression:
        if len(call.parameters) != 1:
            raise CompileTimeError(
                f'Type conversion "{call.function_name}" expects 1 argument, '
                f'got {len(call.parameters)}.'
            )

        parameter = call.parameters[0]
        if (
            type(parameter) is LiteralExpression
            and (
                parameter.value is None
                or type(parameter.value) in {bool, int, float, str, bytes}
            )
        ):
            key = (call.function_name, parameter.type, parameter.value)
            if key in self.literal_conversion_cache:
                cached = self.literal_conversion_cache[key]
            else:
                cached = self._cast_comptime(
                    parameter.value,
                    TypeReference(call.function_name),
                    source_type=parameter.type,
                    memory_raw=True,
                    truncate=True,
                )
                self.literal_conversion_cache[key] = cached
            return LiteralExpression(cached, call.function_name)

        value = self._eval_comptime_expression(parameter, scope)
        target_type = TypeReference(call.function_name)
        return LiteralExpression(
            self._cast_comptime(
                value.value, target_type, source_type=value.type, memory_raw=True,
                truncate=True,
            ),
            call.function_name,
        )

    def _eval_comptime_method_call(
        self, call: FunctionCall, scope: CompileTimeScope
    ) -> LiteralExpression:
        if not call.function_name and isinstance(call.callee, MemberExpression):
            receiver_name = None
            method_name = call.callee.member
            receiver = self.executor._receiver_cell(call.callee.target, scope)
        elif '.' not in call.function_name:
            return self._eval_comptime_function_call(call, scope)
        else:
            receiver_name, method_name = call.function_name.rsplit('.', 1)
            declaration = self.types.get(receiver_name)
            if isinstance(declaration, EnumDeclaration) and any(
                variant.name == method_name for variant in declaration.variants
            ):
                return self.executor._eval_enum_variant(
                    EnumVariantExpression(
                        TypeReference(receiver_name), method_name, list(call.parameters)
                    ),
                    scope,
                )
            receiver = scope.get(receiver_name)
            if receiver is None:
                raise CompileTimeError(f'Unknown comptime receiver "{receiver_name}".')
        if (
            type(receiver.value) is ComptimeBorrowValue
            and receiver.value.cell is not None
        ):
            receiver = receiver.value.cell
        receiver_label = receiver_name or _place_label(call.callee.target if call.callee is not None else 'self')
        if type(receiver.value) is ComptimeUnassigned:
            receiver_type = receiver.value.type_ref
            receiver_declaration = self.types.get(self._type_name(receiver_type))
            if getattr(receiver_declaration, 'source_name', None) in {'Vector', 'StringBuilder'}:
                if method_name != 'init':
                    _require_assigned(receiver, receiver_label)
                # `init` assigns an unassigned intrinsic resource.
                receiver.value = self._default_literal(receiver_type, CompileTimeScope()).value
            elif type(receiver_declaration) is TypeDeclaration:
                candidate = self._method_declaration_for(receiver_declaration, method_name)
                if candidate.self_parameter is None or not borrow_assigns_referent(
                    candidate.self_parameter.type
                ):
                    _require_assigned(receiver, receiver_label)
                # An `&out self` method assigns it field by field.
                self._open_for_assignment(receiver)
            else:
                _require_assigned(receiver, receiver_label)
        if type(receiver.value) is ComptimeVectorValue:
            return self._eval_comptime_vector_method(
                receiver.value, method_name, call.parameters, scope
            )
        if type(receiver.value) in {
            ComptimeFileValue, ComptimeStringValue, ComptimeStringBuilderValue
        }:
            return self._eval_comptime_resource_method(
                receiver.value, method_name, call.parameters, scope
            )
        receiver_value = self._comptime_struct_value(
            receiver, receiver_name or receiver.type
        )
        type_decl = self._type_declaration_for(receiver_value.type_ref)
        method = self._method_declaration_for(type_decl, method_name)
        self_assigns = (
            method.self_parameter is not None and borrow_assigns_referent(method.self_parameter.type)
        )
        if not self_assigns:
            _require_assigned(receiver, receiver_label)

        expected = len(method.parameters)
        actual = len(call.parameters)
        if actual != expected:
            raise CompileTimeError(
                f'Method "{self._type_name(receiver_value.type_ref)}.{method_name}" expects {expected} argument(s), got {actual}.'
            )

        method_scope = CompileTimeScope(scope)
        method_scope.declare('self', self._self_borrow(receiver, method))
        for parameter, argument in zip(method.parameters, call.parameters):
            value = self._eval_comptime_argument(
                argument, parameter.type, scope
            )
            method_scope.declare(parameter.name, value)

        return_type = self._apply_type_reference(method.return_type, method_scope)
        returned = self._eval_comptime_statements(method.body, method_scope)
        self._require_out_parameters_assigned(method.parameters, method_scope)
        if self_assigns:
            try:
                _require_assigned(receiver, 'self')
            except CompileTimeError:
                raise CompileTimeError('"self" must be initialized before returning.') from None
        if returned is None:
            if self._is_void_type(return_type):
                return LiteralExpression(None, 'void')
            raise CompileTimeError(
                f'Comptime method call "{call.function_name}" did not return a value.'
            )
        return LiteralExpression(
            self._cast_comptime(returned.value, return_type, source_type=returned.type),
            self._type_name(return_type),
        )

    def _eval_comptime_vector_method(
        self,
        vector: ComptimeVectorValue,
        method_name: str,
        arguments: list[Expression],
        scope: CompileTimeScope,
    ) -> LiteralExpression:
        if method_name == 'init':
            if len(arguments) != 2:
                raise CompileTimeError('Vector.init expects allocator and initial capacity.')
            allocator = self._eval_comptime_expression(arguments[0], scope)
            requested = self._eval_comptime_expression(arguments[1], scope)
            capacity = int(requested.value)
            maximum = self._comptime_static_allocator_capacity(allocator)
            if maximum is not None:
                if capacity > maximum:
                    self._raise_comptime_simple_error('CapacityError')
                capacity = maximum
            vector.capacity = max(0, capacity)
            vector.maximum_capacity = maximum
            return LiteralExpression(None, 'void')
        if method_name == 'push':
            if len(arguments) != 1:
                raise CompileTimeError('Vector.push expects one value.')
            value = self._eval_comptime_expression(arguments[0], scope)
            item = LiteralExpression(
                self._cast_comptime(
                    value.value, vector.element_type, source_type=value.type
                ),
                self._type_name(vector.element_type),
            )
            if len(vector.elements) == vector.capacity:
                next_capacity = max(1, vector.capacity * 2)
                if vector.maximum_capacity is not None and next_capacity > vector.maximum_capacity:
                    self._raise_comptime_simple_error('CapacityError')
                vector.capacity = next_capacity
            vector.elements.append(item)
            return LiteralExpression(None, 'void')
        if method_name == 'reserve':
            if len(arguments) != 1:
                raise CompileTimeError('Vector.reserve expects one capacity.')
            minimum = int(self._eval_comptime_expression(arguments[0], scope).value)
            if vector.maximum_capacity is not None and minimum > vector.maximum_capacity:
                self._raise_comptime_simple_error('CapacityError')
            vector.capacity = max(vector.capacity, minimum)
            return LiteralExpression(None, 'void')
        if method_name == 'as_slice':
            if arguments:
                raise CompileTimeError('Vector.as_slice expects no arguments.')
            array = ComptimeArrayValue(copy.deepcopy(vector.element_type), vector.elements)
            type_ref = self._slice_type(vector.element_type, 'in')
            return LiteralExpression(
                ComptimeBorrowValue(
                    type_ref, False, array=array, start=0, length=len(vector.elements)
                ),
                self._type_name(type_ref),
            )
        if method_name == 'len':
            return LiteralExpression(len(vector.elements), 'usize')
        if method_name == 'capacity':
            return LiteralExpression(vector.capacity, 'usize')
        if method_name == 'remaining_capacity':
            return LiteralExpression(vector.capacity - len(vector.elements), 'usize')
        if method_name == 'is_empty':
            return LiteralExpression(not vector.elements, 'bool')
        if method_name == 'is_full':
            return LiteralExpression(len(vector.elements) == vector.capacity, 'bool')
        if method_name == 'get':
            index = int(self._eval_comptime_expression(arguments[0], scope).value)
            if index < 0 or index >= len(vector.elements):
                self._raise_comptime_simple_error('BoundsError')
            type_ref = self._element_borrow_type(vector.element_type, 'in')
            return LiteralExpression(
                ComptimeBorrowValue(type_ref, False, cell=vector.elements[index]),
                self._type_name(type_ref),
            )
        if method_name == 'replace':
            if len(arguments) != 2:
                raise CompileTimeError('Vector.replace expects index and value.')
            index = int(self._eval_comptime_expression(arguments[0], scope).value)
            if index < 0 or index >= len(vector.elements):
                self._raise_comptime_simple_error('BoundsError')
            value = self._eval_comptime_expression(arguments[1], scope)
            replacement = LiteralExpression(
                self._cast_comptime(
                    value.value, vector.element_type, source_type=value.type
                ),
                self._type_name(vector.element_type),
            )
            previous = vector.elements[index]
            vector.elements[index] = replacement
            return previous
        if method_name == 'pop':
            if not vector.elements:
                self._raise_comptime_simple_error('BoundsError')
            return vector.elements.pop()
        if method_name in {'clear', 'deinit'}:
            # Elements are not destroyed (D15); only the vector's storage is.
            vector.elements.clear()
            return LiteralExpression(None, 'void')
        raise CompileTimeError(f'Comptime Vector method "{method_name}" is not implemented.')

    def _eval_comptime_resource_method(
        self, resource, method_name: str, arguments: list[Expression], scope: CompileTimeScope
    ) -> LiteralExpression:
        if type(resource) is ComptimeStringValue:
            if method_name == 'as_str':
                return LiteralExpression(resource.data.decode('utf-8'), 'str')
            if method_name == 'bytes':
                array = ComptimeArrayValue(
                    TypeReference('u8'),
                    [LiteralExpression(byte, 'u8') for byte in resource.data],
                )
                type_ref = self._slice_type(TypeReference('u8'), 'in')
                return LiteralExpression(
                    ComptimeBorrowValue(type_ref, False, array=array, length=len(resource.data)),
                    self._type_name(type_ref),
                )
            if method_name == 'len':
                return LiteralExpression(len(resource.data), 'usize')
            if method_name == 'is_empty':
                return LiteralExpression(not resource.data, 'bool')
            if method_name in {'deinit', 'clear'}:
                resource.data = b''
                return LiteralExpression(None, 'void')
        if type(resource) is ComptimeStringBuilderValue:
            if method_name == 'init':
                resource.data.clear()
                return LiteralExpression(None, 'void')
            if method_name == 'append_bytes':
                value = self._eval_comptime_expression(arguments[0], scope)
                if type(value.value) is not ComptimeBorrowValue:
                    raise CompileTimeError('StringBuilder.append_bytes expects a byte slice.')
                for index in range(value.value.window_length()):
                    resource.data.append(int(value.value.element_cell(index).value))
                return LiteralExpression(None, 'void')
            if method_name == 'append':
                value = self._eval_comptime_expression(arguments[0], scope)
                resource.data.extend(str(value.value).encode('utf-8'))
                return LiteralExpression(None, 'void')
            if method_name == 'len':
                return LiteralExpression(len(resource.data), 'usize')
            if method_name == 'deinit':
                resource.data.clear()
                return LiteralExpression(None, 'void')
        if type(resource) is ComptimeFileValue:
            if method_name == 'tell':
                return LiteralExpression(resource.position, 'usize')
            if method_name == 'seek_start':
                resource.position = int(self._eval_comptime_expression(arguments[0], scope).value)
                return LiteralExpression(resource.position, 'usize')
            if method_name == 'seek_current':
                resource.position += int(self._eval_comptime_expression(arguments[0], scope).value)
                return LiteralExpression(resource.position, 'usize')
            if method_name == 'seek_end':
                resource.position = len(resource.data) + int(
                    self._eval_comptime_expression(arguments[0], scope).value
                )
                return LiteralExpression(resource.position, 'usize')
            if method_name == 'deinit':
                resource.open = False
                return LiteralExpression(None, 'void')
            if method_name in {'write', 'write_all', 'write_str', 'flush'}:
                raise CompileTimeError(f'Read-only comptime IO rejects File.{method_name}.')
        raise CompileTimeError(
            f'Comptime resource method "{method_name}" is not implemented.'
        )

    def _comptime_static_allocator_capacity(self, allocator: LiteralExpression) -> int | None:
        if type(allocator.value) is not ComptimeStructValue:
            return None
        declaration = self.types.get(self._type_name(allocator.value.type_ref))
        if declaration is None or declaration.source_name != 'StaticAllocator':
            return None
        storage = allocator.value.fields.get('storage')
        if storage is not None and type(storage.value) is ComptimeArrayValue:
            return len(storage.value.elements)
        return None

    def _raise_comptime_simple_error(self, type_name: str) -> None:
        module = 'std.collections.vector' if type_name == 'BoundsError' else 'std.memory'
        declaration = next((candidate for candidate in self.types.values()
                            if candidate.module_name == module and candidate.source_name == type_name),
                           self.types.get(type_name))
        if declaration is not None:
            type_name = declaration.name
        payload = LiteralExpression(
            ComptimeStructValue(TypeReference(type_name), {})
            if declaration is not None else None,
            type_name,
        )
        raise ComptimeRaisedError(type_name, payload)

    def _eval_comptime_statements(
        self, statements: Iterable[Statement], scope: CompileTimeScope
    ) -> LiteralExpression | None:
        try:
            if self.executor.lexical_depth:
                returned = self.executor._execute_owned_statements(statements, scope, allow_return=True)
            else:
                returned = self.executor._execute_statements(statements, scope, allow_return=True)
        except ComptimeRaisedError as err:
            if self.executor.propagates_errors():
                raise
            raise CompileTimeError(
                f'Unhandled comptime error "{err.type_name}".'
            ) from err
        if returned is None:
            return None
        return returned.value

    def _eval_comptime_statement(
        self, statement: Statement, scope: CompileTimeScope
    ) -> LiteralExpression | None:
        try:
            returned = self.executor._execute_statement(statement, scope, allow_return=True)
        except ComptimeRaisedError as err:
            raise CompileTimeError(
                f'Unhandled comptime error "{err.type_name}".'
            ) from err
        if returned is None:
            return None
        return returned.value

    def _compare_comptime_values(
        self, left: LiteralExpression, right: LiteralExpression, operator: str
    ) -> bool:
        merged_type = self._merge_types(left, right)
        if merged_type == 'str' and operator not in {'==', '!='}:
            raise CompileTimeError(f'Operator "{operator}" is not implemented for comptime strings.')
        if is_bool_type(merged_type) and operator not in {'==', '!='}:
            raise CompileTimeError(f'Operator "{operator}" is not implemented for comptime bool values.')
        if is_raw_byte_type(merged_type) and operator not in {'==', '!='}:
            raise CompileTimeError(f'Operator "{operator}" is not implemented for comptime raw byte values.')
        if operator == '==':
            return left.value == right.value
        if operator == '!=':
            return left.value != right.value
        if operator == '<':
            return left.value < right.value
        if operator == '>':
            return left.value > right.value
        if operator == '<=':
            return left.value <= right.value
        if operator == '>=':
            return left.value >= right.value
        raise CompileTimeError(f'Unknown comptime comparison operator "{operator}".')

    def _is_truthy(self, value: LiteralExpression) -> bool:
        if (
            isinstance(value.value, ComptimeBorrowValue)
            and value.value.array is None
            and value.value.cell is not None
        ):
            value = value.value.cell
        if is_bool_type(value.type):
            return bool(value.value)
        raise CompileTimeError(f'Cannot use comptime value of type "{value.type}" as a condition.')

    def _default_literal(
        self, type_ref: TypeReference, scope: CompileTimeScope
    ) -> LiteralExpression:
        return LiteralExpression(self._default_value(type_ref, scope), self._type_name(type_ref))

    def _is_comptime_struct_literal(self, value: LiteralExpression) -> bool:
        return type(value.value) is ComptimeStructValue

    def _is_comptime_opaque_literal(self, value: LiteralExpression) -> bool:
        return type(value.value) is ComptimeOpaqueValue

    def _is_comptime_array_literal(self, value: LiteralExpression) -> bool:
        return type(value.value) is ComptimeArrayValue

    def _is_comptime_borrow_literal(self, value: LiteralExpression) -> bool:
        return type(value.value) is ComptimeBorrowValue

    def _comptime_struct_value(
        self, value: LiteralExpression, name: str
    ) -> ComptimeStructValue:
        if type(value.value) is not ComptimeStructValue:
            raise CompileTimeError(f'Comptime value "{name}" is not a struct value.')
        return value.value

    def _is_comptime_struct_expression(self, expression: Expression) -> bool:
        return type(expression) is LiteralExpression and self._is_comptime_struct_literal(expression)

    def _reject_runtime_comptime_struct_literals(
        self, expressions: Iterable[Expression], function_name: str
    ) -> None:
        for expression in expressions:
            if type(expression) is not LiteralExpression:
                continue
            if self._is_comptime_struct_literal(expression):
                raise CompileTimeError(
                    f'Runtime call to function "{function_name}" cannot receive a comptime struct value.'
                )
            if (
                self._is_comptime_array_literal(expression)
                or self._is_comptime_borrow_literal(expression)
                or self._is_comptime_opaque_literal(expression)
            ):
                raise CompileTimeError(
                    f'Runtime call to function "{function_name}" cannot receive a comptime memory value.'
                )

    def _apply_expression_for_argument(
        self, expression: Expression, scope: CompileTimeScope
    ) -> tuple[list[Statement], Expression]:
        if type(expression) is TypeExpression:
            raise CompileTimeError('Type expressions can only be used by sizeof and alignof.')
        if type(expression) is VariableExpression:
            value = scope.get(expression.name)
            if value is not None:
                if value.type == 'type':
                    raise CompileTimeError(f'Cannot use type "{expression.name}" as a value.')
                if self._is_comptime_opaque_literal(value):
                    raise CompileTimeError(
                        f'Cannot pass opaque comptime value "{expression.name}" of type "{value.type}" to runtime code.'
                    )
                return [], copy.deepcopy(value)
            return [], copy.deepcopy(expression)
        return self._apply_expression(expression, scope)

    def _apply_constructor_args(
        self, arguments: Iterable[Expression] | None, scope: CompileTimeScope
    ) -> tuple[list[Statement], list[Expression] | None]:
        if arguments is None:
            return [], None
        prelude: list[Statement] = []
        lowered_arguments: list[Expression] = []
        for argument in arguments:
            argument_prelude, lowered_argument = self._apply_expression(argument, scope)
            prelude.extend(argument_prelude)
            lowered_arguments.append(lowered_argument)
        return prelude, lowered_arguments

    def _cast_comptime(
        self,
        value: object,
        type_ref: TypeReference,
        source_type: str | None = None,
        memory_raw: bool = False,
        truncate: bool = False,
    ) -> object:
        if type_ref.pointer_mode is not None:
            raise CompileTimeFeatureNotImplemented(
                'Comptime raw pointer values are not implemented yet.'
            )
        if (
            isinstance(value, ComptimeBorrowValue)
            and value.array is None
            and value.cell is not None
            and type_ref.borrow is None
        ):
            return self._cast_comptime(
                value.cell.value,
                type_ref,
                source_type=value.cell.type,
                memory_raw=memory_raw,
                truncate=truncate,
            )
        if self._is_type_type(type_ref):
            if type(value) is TypeReference:
                return copy.deepcopy(value)
            if isinstance(value, str):
                return TypeReference(value)
            raise CompileTimeError(f'Cannot convert {value!r} to type "type".')
        if self._is_void_type(type_ref):
            if value is None:
                return None
            raise CompileTimeError(f'Cannot convert {value!r} to type "void".')
        if self._is_str_type(type_ref):
            if isinstance(value, str):
                return value
            raise CompileTimeError(f'Cannot convert {value!r} to type "str".')
        if type(value) is ComptimeOpaqueValue:
            if self._type_name(value.type_ref) == self._type_name(type_ref):
                return copy.deepcopy(value)
            raise CompileTimeError(
                f'Cannot convert opaque comptime value of type "{self._type_name(value.type_ref)}" to type "{self._type_name(type_ref)}".'
            )
        if self._is_borrow_type(type_ref):
            if type(value) is ComptimeBorrowValue:
                return self._cast_comptime_borrow(value, type_ref)
            if self._is_opaque_comptime_type(type_ref):
                return ComptimeOpaqueValue(copy.deepcopy(type_ref), value)
            return self._cast_comptime_borrow(value, type_ref)
        if self._is_opaque_comptime_type(type_ref):
            return ComptimeOpaqueValue(copy.deepcopy(type_ref), value)
        if self._is_array_type(type_ref):
            return self._cast_comptime_array(value, type_ref, source_type=source_type)
        if self._is_slice_type(type_ref):
            raise CompileTimeError(f'Cannot convert {value!r} to bare slice type "{self._type_name(type_ref)}".')
        type_name = self._type_name(type_ref)
        declaration = self.types.get(type_name)
        if declaration is not None and declaration.source_name == 'Vector':
            if type(value) is not ComptimeVectorValue:
                raise CompileTimeError(f'Cannot convert {value!r} to comptime Vector.')
            return value
        if declaration is not None and declaration.source_name == 'File':
            if type(value) is ComptimeFileValue:
                return value
            raise CompileTimeError(f'Cannot convert {value!r} to comptime File.')
        if declaration is not None and declaration.source_name == 'String':
            if type(value) is ComptimeStringValue:
                return value
            raise CompileTimeError(f'Cannot convert {value!r} to comptime String.')
        if declaration is not None and declaration.source_name == 'StringBuilder':
            if type(value) is ComptimeStringBuilderValue:
                return value
            raise CompileTimeError(f'Cannot convert {value!r} to comptime StringBuilder.')
        if type_name == 'UnionVariant':
            if value is None or type(value) is ComptimeUnionVariant:
                return copy.deepcopy(value)
            raise CompileTimeError(f'Cannot convert {value!r} to UnionVariant.')
        if type_name == 'UnionField':
            if value is None or type(value) is ComptimeUnionField:
                return copy.deepcopy(value)
            raise CompileTimeError(f'Cannot convert {value!r} to UnionField.')
        if type(declaration) is EnumDeclaration:
            if (
                type(value) is not ComptimeEnumValue
                or self._type_name(value.type_ref) != type_name
            ):
                raise CompileTimeError(
                    f'Cannot convert comptime union value to type "{type_name}".'
                )
            return copy.deepcopy(value)
        if is_builtin_type(type_name):
            try:
                return cast_builtin_value(
                    value, type_name, source_type=source_type, memory_raw=memory_raw,
                    truncate=truncate,
                )
            except (TypeError, ValueError, OverflowError) as err:
                raise CompileTimeError(f'Cannot convert {value!r} to type "{type_name}".') from err
        if self._is_struct_type(type_ref):
            if type(value) is not ComptimeStructValue:
                raise CompileTimeError(
                    f'Cannot convert {value!r} to type "{self._type_name(type_ref)}".'
                )
            if self._type_name(value.type_ref) != self._type_name(type_ref):
                raise CompileTimeError(
                    f'Cannot convert comptime value of type "{self._type_name(value.type_ref)}" to type "{self._type_name(type_ref)}".'
                )
            return copy.deepcopy(value)
        raise CompileTimeFeatureNotImplemented(
            f'Comptime type "{self._type_name(type_ref)}" is not implemented yet.'
        )

    def _unassigned_literal(
        self, type_ref: TypeReference, scope: CompileTimeScope, *, by_field: bool
    ) -> LiteralExpression:
        """Storage with no value yet (D14). A struct is assigned field by field,
        as at runtime; `MaybeUninit(T)` storage needs no assignment."""
        name = self._type_name(type_ref)
        if not self._comptime_has_lifetime(type_ref):
            return self._default_literal(type_ref, scope)
        declaration = self.types.get(name)
        if (
            by_field
            and type(declaration) is TypeDeclaration
            and not declaration.extern
            and type_ref.array_size is None
            and declaration.source_name not in {'Vector', 'StringBuilder'}
            and self._is_struct_type(type_ref)
        ):
            fields: dict[str, LiteralExpression] = {}
            for field in declaration.fields:
                field_type = self._apply_type_reference(field.type, scope)
                if self._comptime_has_lifetime(field_type):
                    fields[field.name] = LiteralExpression(
                        ComptimeUnassigned(copy.deepcopy(field_type)), self._type_name(field_type)
                    )
                else:
                    fields[field.name] = self._default_literal(field_type, scope)
            return LiteralExpression(ComptimeStructValue(copy.deepcopy(type_ref), fields), name)
        return LiteralExpression(ComptimeUnassigned(copy.deepcopy(type_ref)), name)

    def _self_borrow(self, receiver: LiteralExpression, method: FunctionDeclaration) -> LiteralExpression:
        """`self` is a borrow of the receiver with the method's access mode, so
        `&in self` cannot write it (D16)."""
        mode = method.self_parameter.type.borrow if method.self_parameter is not None else 'inout'
        type_ref = self._literal_type_reference(receiver)
        type_ref.borrow = mode
        return LiteralExpression(
            ComptimeBorrowValue(type_ref, borrow_mode_can_write(mode), cell=receiver),
            self._type_name(type_ref),
        )

    def _open_for_assignment(self, cell: LiteralExpression) -> None:
        """An unassigned struct reached through `&out` is assigned field by field."""
        if type(cell.value) is ComptimeUnassigned:
            opened = self._unassigned_literal(cell.value.type_ref, CompileTimeScope(), by_field=True)
            cell.value = opened.value

    def _require_out_parameters_assigned(
        self, parameters: Iterable[VariableDeclaration], scope: CompileTimeScope
    ) -> None:
        """A normal return leaves every sized `&out` parameter assigned (D16)."""
        for parameter in parameters:
            if not borrow_assigns_referent(parameter.type):
                continue
            bound = scope.variables.get(parameter.name)
            if bound is None:
                continue
            cell = bound.value.cell if type(bound.value) is ComptimeBorrowValue else bound
            if cell is None:
                continue
            try:
                _require_assigned(cell, parameter.name)
            except CompileTimeError:
                raise CompileTimeError(
                    f'"{parameter.name}" must be initialized before returning.'
                ) from None

    def _comptime_has_lifetime(self, type_ref: TypeReference) -> bool:
        return getattr(self.types.get(type_ref.name), 'language_item', None) != 'MaybeUninit'

    def _declared_comptime_value(
        self, declaration: VariableDeclaration, runtime_type: TypeReference, scope: CompileTimeScope
    ) -> LiteralExpression:
        """A declaration without an initializer holds no value; with constructor
        arguments, `init` assigns it, except for the intrinsic comptime resources."""
        intrinsic = getattr(self.types.get(self._type_name(runtime_type)), 'source_name', None) in {
            'Vector', 'StringBuilder'
        }
        if declaration.constructor_args is not None and intrinsic:
            return self._default_literal(runtime_type, scope)
        return self._unassigned_literal(runtime_type, scope, by_field=True)

    def _default_value(
        self, type_ref: TypeReference, scope: CompileTimeScope | None = None
    ) -> object:
        if type_ref.pointer_mode is not None:
            raise CompileTimeFeatureNotImplemented(
                'Comptime raw pointer values are not implemented yet.'
            )
        type_name = self._type_name(type_ref)
        if type_name in {'UnionVariant', 'UnionField'}:
            return None
        if is_builtin_type(type_name):
            return default_builtin_value(type_name)
        if self._is_str_type(type_ref):
            return str()
        if self._is_array_type(type_ref):
            size = self._array_size_value(type_ref.array_size, scope or CompileTimeScope())
            element_type = self._element_type(type_ref)
            return ComptimeArrayValue(
                copy.deepcopy(element_type),
                [self._default_literal(element_type, scope or CompileTimeScope()) for _ in range(size)],
            )
        if self._is_borrow_type(type_ref) or self._is_slice_type(type_ref):
            raise CompileTimeFeatureNotImplemented(
                f'Comptime type "{self._type_name(type_ref)}" is not implemented yet.'
            )
        if self._is_void_type(type_ref):
            raise CompileTimeError('Variables of type "void" are not allowed.')
        if self._is_type_type(type_ref):
            raise CompileTimeError('Comptime type variables must have an initializer.')
        declaration = self.types.get(type_name)
        if declaration is not None and declaration.source_name == 'Vector':
            push = next((method for method in declaration.methods if method.name == 'push'), None)
            if push is None or len(push.parameters) != 1:
                raise CompileTimeError('Specialized Vector has no concrete push parameter.')
            element_type = copy.deepcopy(push.parameters[0].type)
            return ComptimeVectorValue(copy.deepcopy(type_ref), element_type, [])
        if declaration is not None and declaration.source_name == 'StringBuilder':
            return ComptimeStringBuilderValue(copy.deepcopy(type_ref), bytearray())
        if type(declaration) is EnumDeclaration:
            if not declaration.variants:
                raise CompileTimeError(f'Union "{type_name}" has no variants.')
            variant = declaration.variants[0]
            return ComptimeEnumValue(
                copy.deepcopy(type_ref),
                variant.name,
                0,
                [
                    self._default_literal(parameter.type, scope or CompileTimeScope())
                    for parameter in variant.parameters
                ],
            )
        if self._is_struct_type(type_ref):
            return self._default_struct_value(type_ref, scope or CompileTimeScope())
        raise CompileTimeFeatureNotImplemented(
            f'Comptime type "{self._type_name(type_ref)}" is not implemented yet.'
        )

    def _default_struct_value(
        self, type_ref: TypeReference, scope: CompileTimeScope
    ) -> ComptimeStructValue:
        type_decl = self._type_declaration_for(type_ref)
        fields: dict[str, LiteralExpression] = {}
        for field in type_decl.fields:
            field_type = self._apply_type_reference(field.type, scope)
            if self._is_void_type(field_type):
                raise CompileTimeError(f'Field "{field.name}" cannot have type "void".')
            try:
                fields[field.name] = self._default_literal(field_type, scope)
            except CompileTimeFeatureNotImplemented:
                if not self._is_opaque_comptime_type(field_type):
                    raise
                fields[field.name] = LiteralExpression(
                    ComptimeOpaqueValue(copy.deepcopy(field_type)),
                    self._type_name(field_type),
                )
        return ComptimeStructValue(copy.deepcopy(type_ref), fields)

    def _merge_types(self, left: LiteralExpression, right: LiteralExpression) -> str:
        if left.type == right.type:
            return left.type
        raise CompileTimeError(
            f'Cannot combine comptime values of type "{left.type}" and "{right.type}".'
        )

    def _variant_name(
        self, base_name: str, comptime_key: tuple[tuple[str, object, str], ...]
    ) -> str:
        suffix = '$'.join(
            f'{name}${self._sanitize_value(value)}' for name, value, _ in comptime_key
        )
        return f'{base_name}$comptime${suffix}'

    def _sanitize_value(self, value: object) -> str:
        if type(value) is bool:
            return 'true' if value else 'false'
        if type(value) is TypeReference:
            return self._sanitize_value(self._type_key(value))
        if type(value) is ComptimeStructValue:
            return self._sanitize_value(self._key_value(value))
        if type(value) is ComptimeArrayValue:
            return self._sanitize_value(self._key_value(value))
        if type(value) is ComptimeBorrowValue:
            raise CompileTimeError(
                f'Comptime borrow of type "{self._type_name(value.type_ref)}" cannot be used as a specialization key.'
            )
        if type(value) is ComptimeOpaqueValue:
            raise CompileTimeError(
                f'Opaque comptime value of type "{self._type_name(value.type_ref)}" cannot be used as a specialization key.'
            )
        if isinstance(value, tuple):
            return '_'.join(self._sanitize_value(item) for item in value)

        chars: list[str] = []
        previous_was_separator = False
        for char in str(value):
            if char.isascii() and (char.isalnum() or char == '_'):
                chars.append(char)
                previous_was_separator = False
            elif char == '-':
                chars.append('minus_')
                previous_was_separator = True
            elif not previous_was_separator:
                chars.append('_')
                previous_was_separator = True

        candidate = ''.join(chars).strip('_')
        return candidate or 'value'

    def _key_value(self, value: object) -> object:
        if type(value) is TypeReference:
            return self._type_key(value)
        if type(value) is ComptimeStructValue:
            return (
                self._type_key(value.type_ref),
                tuple((name, self._key_value(field.value), field.type) for name, field in value.fields.items()),
            )
        if type(value) is ComptimeArrayValue:
            return (
                self._type_key(value.element_type),
                tuple((self._key_value(item.value), item.type) for item in value.elements),
            )
        if type(value) is ComptimeBorrowValue:
            raise CompileTimeError(
                f'Comptime borrow of type "{self._type_name(value.type_ref)}" cannot be used as a specialization key.'
            )
        if type(value) is ComptimeOpaqueValue:
            raise CompileTimeError(
                f'Opaque comptime value of type "{self._type_name(value.type_ref)}" cannot be used as a specialization key.'
            )
        return value

    def _type_key(self, type_ref: TypeReference) -> str:
        if type_ref.arguments:
            args = ','.join(str(self._key_value(arg)) for arg in type_ref.arguments)
            name = f'{type_ref.name}({args})'
        else:
            name = type_ref.name
        if type_ref.array_size is not None:
            name = f'{name}[{self._expression_key(type_ref.array_size)}]'
        elif type_ref.is_slice:
            name = f'{name}[]'
        if type_ref.borrow is not None:
            name = f'&{type_ref.borrow} {name}'
        return name

    def _expression_key(self, expression: Expression) -> str:
        if type(expression) is LiteralExpression:
            return str(self._key_value(expression.value))
        if type(expression) is VariableExpression:
            return expression.name
        if type(expression) is CompositeExpression:
            return f'({self._expression_key(expression.left)}{expression.operator}{self._expression_key(expression.right)})'
        if type(expression) is FunctionCall:
            args = ','.join(self._expression_key(argument) for argument in expression.parameters)
            return f'{expression.function_name}({args})'
        if type(expression) is TypeExpression:
            return self._type_key(expression.type_ref)
        return type(expression).__name__

    def _cast_comptime_borrow(self, value: object, type_ref: TypeReference) -> ComptimeBorrowValue | ComptimeOpaqueValue:
        if type(value) is ComptimeOpaqueValue:
            if self._type_name(value.type_ref) == self._type_name(type_ref):
                return copy.deepcopy(value)
            raise CompileTimeError(
                f'Cannot convert opaque comptime value of type "{self._type_name(value.type_ref)}" to type "{self._type_name(type_ref)}".'
            )
        if type(value) is not ComptimeBorrowValue:
            raise CompileTimeError(f'Cannot convert {value!r} to type "{self._type_name(type_ref)}".')
        actual_mode = value.type_ref.borrow or ('inout' if value.mutable else 'in')
        if not borrow_mode_compatible(type_ref.borrow, actual_mode):
            raise CompileTimeError(f'Cannot convert borrow to type "{self._type_name(type_ref)}".')
        if not self._borrow_compatible(type_ref, value.type_ref):
            raise CompileTimeError(
                f'Cannot convert comptime borrow of type "{self._type_name(value.type_ref)}" to type "{self._type_name(type_ref)}".'
            )
        return value.as_type(type_ref)

    def _cast_comptime_array(
        self, value: object, type_ref: TypeReference, source_type: str | None = None
    ) -> ComptimeArrayValue:
        if type(value) is not ComptimeArrayValue:
            raise CompileTimeError(f'Cannot convert {value!r} to type "{self._type_name(type_ref)}".')
        expected_size = self._literal_array_size(type_ref)
        if len(value.elements) != expected_size:
            raise CompileTimeError(
                f'Cannot convert comptime array of length {len(value.elements)} to type "{self._type_name(type_ref)}".'
            )
        expected_element_type = self._element_type(type_ref)
        if (
            value.element_type is not None
            and self._type_name(value.element_type) != self._type_name(expected_element_type)
        ):
            raise CompileTimeError(f'Cannot convert comptime array to type "{self._type_name(type_ref)}".')
        return ComptimeArrayValue(
            copy.deepcopy(expected_element_type),
            [
                LiteralExpression(
                    self._cast_comptime(item.value, expected_element_type, source_type=item.type),
                    self._type_name(expected_element_type),
                )
                for item in value.elements
            ],
        )

    def _borrow_compatible(self, expected: TypeReference, actual: TypeReference) -> bool:
        if actual.borrow is None:
            return False
        if not borrow_mode_compatible(expected.borrow, actual.borrow):
            return False
        if self._type_name(self._element_type(expected)) == 'c_void':
            return True
        if self._is_array_type(expected):
            return self._same_array_type(expected, actual)
        if self._is_slice_type(expected):
            return self._is_slice_type(actual) and self._same_element_type(expected, actual)
        return self._same_element_type(expected, actual)

    def _same_array_type(self, left: TypeReference, right: TypeReference) -> bool:
        return (
            self._is_array_type(right)
            and self._same_element_type(left, right)
            and self._literal_array_size(left) == self._literal_array_size(right)
        )

    def _same_element_type(self, left: TypeReference, right: TypeReference) -> bool:
        return self._type_name(self._element_type(left)) == self._type_name(self._element_type(right))

    def _literal_type_reference(self, value: LiteralExpression) -> TypeReference:
        if type(value.value) is ComptimeVectorValue:
            return copy.deepcopy(value.value.type_ref)
        if type(value.value) in {
            ComptimeFileValue, ComptimeStringValue, ComptimeStringBuilderValue
        }:
            return copy.deepcopy(value.value.type_ref)
        if type(value.value) is ComptimeArrayValue:
            return self._array_type(value.value)
        if type(value.value) is ComptimeBorrowValue:
            return copy.deepcopy(value.value.type_ref)
        if type(value.value) in {ComptimeOpaqueValue, ComptimeUnassigned}:
            return copy.deepcopy(value.value.type_ref)
        return TypeReference(value.type)

    def _array_type(self, value: ComptimeArrayValue) -> TypeReference:
        if value.element_type is None:
            raise CompileTimeError('Array literal needs a known array type from its context.')
        return TypeReference(
            value.element_type.name,
            copy.deepcopy(value.element_type.arguments),
            array_size=LiteralExpression(len(value.elements), 'i32'),
        )

    def _slice_type(self, element_type: TypeReference, borrow: str) -> TypeReference:
        return TypeReference(
            element_type.name,
            copy.deepcopy(element_type.arguments),
            is_slice=True,
            borrow=borrow,
        )

    def _element_borrow_type(self, element_type: TypeReference, borrow: str) -> TypeReference:
        return TypeReference(
            element_type.name,
            copy.deepcopy(element_type.arguments),
            borrow=borrow,
        )

    def _element_type(self, type_ref: TypeReference) -> TypeReference:
        return TypeReference(type_ref.name, copy.deepcopy(type_ref.arguments))

    def _is_array_type(self, type_ref: TypeReference) -> bool:
        return type_ref.array_size is not None

    def _is_slice_type(self, type_ref: TypeReference) -> bool:
        return type_ref.is_slice

    def _is_borrow_type(self, type_ref: TypeReference) -> bool:
        return type_ref.borrow is not None

    def _array_size_value(self, expression: Expression | None, scope: CompileTimeScope) -> int:
        if expression is None:
            raise CompileTimeError('Array type is missing a size.')
        value = self._eval_comptime_expression(expression, scope)
        if type(value.value) is bool or type(value.value) is not int:
            raise CompileTimeError(f'Array size must be an integer, got "{value.type}".')
        if value.value < 0:
            raise CompileTimeError(f'Array size must be non-negative, got {value.value}.')
        return value.value

    def _layout_of_type(self, type_ref: TypeReference, scope: CompileTimeScope) -> TypeLayout:
        if self._is_borrow_type(type_ref) and self._is_slice_type(type_ref):
            self._validate_layout_indirection_target(self._element_type(type_ref), scope)
            return self._slice_layout()
        if self._is_borrow_type(type_ref):
            self._validate_layout_indirection_target(self._element_type(type_ref), scope)
            return self._pointer_layout()
        if self._is_slice_type(type_ref):
            self._validate_layout_indirection_target(self._element_type(type_ref), scope)
            return self._slice_layout()
        if self._is_array_type(type_ref):
            count = self._array_size_value(type_ref.array_size, scope)
            element_layout = self._layout_of_type(self._element_type(type_ref), scope)
            return TypeLayout(element_layout.size * count, element_layout.align)

        type_name = self._type_name(type_ref)
        if type_name in {'UnionVariant', 'UnionField'}:
            return self._pointer_layout()
        if type_name in {'void', 'type', 'c_void'}:
            raise CompileTimeError(f'Cannot query layout of type "{type_name}".')
        if type_name == 'c_char':
            return TypeLayout(1, 1)
        if type_name == 'str':
            return self._aggregate_layout([self._pointer_layout(), self._builtin_layout('i32')])
        if is_builtin_type(type_name):
            return self._builtin_layout(type_name)

        declaration = self.types.get(type_name)
        if declaration is None:
            raise CompileTimeError(f'Unknown type "{type_name}" in {self._type_name(type_ref)} layout query.')
        if getattr(declaration, 'extern', False):
            raise CompileTimeError(
                f'Cannot query layout of opaque extern type "{type_name}" by value; use an explicit borrow type.'
            )
        if getattr(declaration, 'language_item', None) == 'MaybeUninit':
            assert declaration.language_item_type is not None
            return self._layout_of_type(declaration.language_item_type, scope)
        if declaration.parameters:
            raise CompileTimeError(f'Generic type "{type_name}" requires comptime arguments.')
        if type(declaration) is EnumDeclaration:
            payloads = []
            for variant in declaration.variants:
                fields = [
                    self._layout_of_type(
                        self._apply_type_reference(parameter.type, scope), scope
                    )
                    for parameter in variant.parameters
                ]
                payloads.append(
                    self._aggregate_layout(fields) if fields else TypeLayout(1, 1)
                )
            payload_size = max(layout.size for layout in payloads)
            payload_align = max(layout.align for layout in payloads)
            tag = self._builtin_layout('u32')
            payload_offset = self._align_layout_value(tag.size, payload_align)
            alignment = max(tag.align, payload_align)
            return TypeLayout(
                self._align_layout_value(payload_offset + payload_size, alignment),
                alignment,
            )
        if not declaration.fields:
            return TypeLayout(1, 1)

        field_layouts = [
            self._layout_of_type(self._apply_type_reference(field.type, scope), scope)
            for field in declaration.fields
        ]
        return self._aggregate_layout(field_layouts)

    @staticmethod
    def _align_layout_value(value: int, alignment: int) -> int:
        return ((value + alignment - 1) // alignment) * alignment

    def _validate_layout_indirection_target(
        self, type_ref: TypeReference, scope: CompileTimeScope
    ) -> None:
        target = self._apply_type_reference(type_ref, scope)
        type_name = self._type_name(target)
        if type_name in {'void', 'type'}:
            raise CompileTimeError(f'Cannot query layout of type "{type_name}".')
        if type_name in {'str', 'c_char', 'c_void'} or is_builtin_type(type_name):
            return

        declaration = self.types.get(type_name)
        if declaration is None:
            raise CompileTimeError(f'Unknown type "{type_name}" in {self._type_name(type_ref)} layout query.')
        if declaration.parameters:
            raise CompileTimeError(f'Generic type "{type_name}" requires comptime arguments.')

    def _builtin_layout(self, type_name: str) -> TypeLayout:
        spec = BUILTIN_TYPE_SPECS[type_name]
        size = max(1, (spec.bits + 7) // 8)
        return TypeLayout(size, size)

    def _pointer_layout(self) -> TypeLayout:
        return self._builtin_layout('usize')

    def _slice_layout(self) -> TypeLayout:
        return self._aggregate_layout([self._pointer_layout(), self._builtin_layout('i32')])

    def _aggregate_layout(self, fields: Iterable[TypeLayout]) -> TypeLayout:
        offset = 0
        aggregate_align = 1
        has_fields = False
        for field in fields:
            has_fields = True
            offset = self._round_up(offset, field.align)
            offset += field.size
            aggregate_align = max(aggregate_align, field.align)
        if not has_fields:
            return TypeLayout(1, 1)
        return TypeLayout(self._round_up(offset, aggregate_align), aggregate_align)

    def _round_up(self, value: int, alignment: int) -> int:
        if alignment <= 0:
            raise CompileTimeError(f'Invalid alignment {alignment}.')
        return ((value + alignment - 1) // alignment) * alignment

    def _literal_array_size(self, type_ref: TypeReference) -> int:
        if type(type_ref.array_size) is not LiteralExpression:
            raise CompileTimeError(
                f'Array type "{self._type_name(type_ref)}" needs a literal size in this context.'
            )
        return int(type_ref.array_size.value)

    def _expression_has_comptime_root(
        self, expression: Expression, scope: CompileTimeScope, constants: bool = False
    ) -> bool:
        """Whether the expression reads a comptime value, or also a `const` if asked.

        A `const` read stays a runtime read unless its position needs a compile-time value.
        """
        if type(expression) is VariableExpression:
            return (
                scope.contains_root(expression.name)
                and (constants or not scope.is_runtime_constant(expression.name))
            )
        if type(expression) is IndexExpression:
            return self._expression_has_comptime_root(expression.target, scope, constants)
        if type(expression) is SliceExpression:
            return self._expression_has_comptime_root(expression.target, scope, constants)
        if type(expression) is BorrowExpression:
            return self._expression_has_comptime_root(expression.expr, scope, constants)
        if type(expression) is UnaryExpression:
            return self._expression_has_comptime_root(expression.expr, scope, constants)
        if type(expression) is CompositeExpression:
            return (
                self._expression_has_comptime_root(expression.left, scope, constants)
                or self._expression_has_comptime_root(expression.right, scope, constants)
            )
        if type(expression) is FunctionCall:
            return any(self._expression_has_comptime_root(argument, scope, constants) for argument in expression.parameters)
        return False

    def _infer_all_raises(self, ast: list[Statement]) -> None:
        functions = {
            node.name: node
            for node in ast
            if type(node) is FunctionDeclaration
        }
        types = {
            node.name: node
            for node in ast
            if type(node) is TypeDeclaration
        }
        methods = [
            (type_decl, method)
            for type_decl in types.values()
            for method in type_decl.methods
        ]

        for declaration in [*functions.values(), *(method for _, method in methods)]:
            if declaration.extern and declaration.raises_inferred:
                raise CompileTimeError(
                    f'Extern function "{declaration.name}" cannot use inferred raises.'
                )

        changed = True
        while changed:
            changed = False
            for declaration in functions.values():
                if not declaration.raises_inferred:
                    continue
                env = {parameter.name: parameter.type for parameter in declaration.parameters}
                inferred = self._without_fatal(declaration, self._infer_raises_from_statements(
                    declaration.body, env, functions, types
                ))
                if self._raise_names(declaration.raises) != self._raise_names(inferred):
                    declaration.raises = inferred
                    changed = True

            for type_decl, method in methods:
                if not method.raises_inferred:
                    continue
                env = {'self': self._method_self_type(type_decl, method)}
                env.update({parameter.name: parameter.type for parameter in method.parameters})
                inferred = self._without_fatal(type_decl, self._infer_raises_from_statements(
                    method.body, env, functions, types
                ))
                if self._raise_names(method.raises) != self._raise_names(inferred):
                    method.raises = inferred
                    changed = True

        for declaration in [*functions.values(), *(method for _, method in methods)]:
            if declaration.raises_inferred:
                declaration.raises_inferred = False

    def _without_fatal(
        self, owner: Statement, inferred: list[TypeReference]
    ) -> list[TypeReference]:
        """An inferred set never includes an error its module declares fatal,
        which becomes fatal in the function instead (D22)."""
        fatal = self.fatal_errors.get(owner.module_name, ())
        return [error for error in inferred if self._type_name(error) not in fatal]

    def _method_self_type(
        self, type_decl: TypeDeclaration, method: FunctionDeclaration
    ) -> TypeReference:
        if method.self_parameter is None:
            raise CompileTimeError(f'Method "{type_decl.name}.{method.name}" must declare an explicit self parameter.')
        parameter_type = copy.deepcopy(method.self_parameter.type)
        if parameter_type.name == 'self':
            parameter_type.name = type_decl.name
        return parameter_type

    def _infer_raises_from_statements(
        self,
        statements: Iterable[Statement],
        env: dict[str, TypeReference],
        functions: dict[str, FunctionDeclaration],
        types: dict[str, TypeDeclaration],
        rethrow_errors: Iterable[TypeReference] = (),
    ) -> list[TypeReference]:
        errors: list[TypeReference] = []
        for statement in statements:
            if type(statement) is VariableDeclaration:
                if statement.expr is not None:
                    self._infer_raises_from_expression(
                        statement.expr, env, functions, types, errors
                    )
                env[statement.name] = statement.type
                if statement.constructor_args is not None:
                    self._infer_raises_from_call(
                        FunctionCall(f'{statement.name}.init', statement.constructor_args),
                        env,
                        functions,
                        types,
                        errors,
                    )
            elif type(statement) is Assignment:
                if type(statement.name) is not str:
                    self._infer_raises_from_expression(
                        statement.name, env, functions, types, errors
                    )
                self._infer_raises_from_expression(
                    statement.expr, env, functions, types, errors
                )
            elif type(statement) is FunctionCall:
                self._infer_raises_from_call(statement, env, functions, types, errors)
            elif type(statement) is CatchExpression:
                self._infer_raises_from_expression(statement, env, functions, types, errors)
            elif type(statement) is Raise:
                self._infer_raises_from_expression(
                    statement.expr, env, functions, types, errors
                )
                error_type = self._infer_expression_type(statement.expr, env, functions, types)
                if error_type is not None:
                    self._add_inferred_error(errors, self._type_name(error_type))
            elif type(statement) is Rethrow:
                self._merge_inferred_errors(errors, rethrow_errors)
            elif type(statement) is Print:
                if statement.expr is not None:
                    self._infer_raises_from_expression(
                        statement.expr, env, functions, types, errors
                    )
            elif type(statement) is Return:
                if statement.expr is not None:
                    self._infer_raises_from_expression(
                        statement.expr, env, functions, types, errors
                    )
            elif type(statement) is If:
                for branch in statement.branches:
                    self._infer_raises_from_expression(
                        branch.condition, env, functions, types, errors
                    )
                    self._merge_inferred_errors(
                        errors,
                        self._infer_raises_from_statements(
                            branch.body, dict(env), functions, types, rethrow_errors
                        ),
                    )
                if statement.else_body is not None:
                    self._merge_inferred_errors(
                        errors,
                        self._infer_raises_from_statements(
                            statement.else_body, dict(env), functions, types, rethrow_errors
                        ),
                    )
            elif type(statement) in {Block, UnsafeBlock}:
                self._merge_inferred_errors(
                    errors, self._infer_raises_from_statements(
                        statement.body, dict(env), functions, types, rethrow_errors
                    ),
                )
            elif type(statement) is While:
                self._infer_raises_from_expression(
                    statement.condition, env, functions, types, errors
                )
                self._merge_inferred_errors(
                    errors,
                    self._infer_raises_from_statements(
                        statement.body, dict(env), functions, types, rethrow_errors
                    ),
                )
            elif type(statement) is For:
                loop_env = dict(env)
                if statement.initializer is not None:
                    self._merge_inferred_errors(
                        errors,
                        self._infer_raises_from_statements(
                            [statement.initializer], loop_env, functions, types, rethrow_errors
                        ),
                    )
                if statement.condition is not None:
                    self._infer_raises_from_expression(
                        statement.condition, loop_env, functions, types, errors
                    )
                if statement.update is not None:
                    self._merge_inferred_errors(
                        errors,
                        self._infer_raises_from_statements(
                            [statement.update], loop_env, functions, types, rethrow_errors
                        ),
                    )
                self._merge_inferred_errors(
                    errors,
                    self._infer_raises_from_statements(
                        statement.body, dict(loop_env), functions, types, rethrow_errors
                    ),
                )
            elif type(statement) is Try:
                try_errors = self._infer_raises_from_statements(
                    statement.body, dict(env), functions, types, rethrow_errors
                )
                remaining, received = self._distribute_errors(try_errors, statement.catches)
                self._merge_inferred_errors(errors, remaining)
                for catch, rethrown in zip(statement.catches, received):
                    catch_env = dict(env)
                    if catch.name is not None:
                        catch_env[catch.name] = catch.error_types[0]
                    self._merge_inferred_errors(
                        errors,
                        self._infer_raises_from_statements(
                            catch.body, catch_env, functions, types, rethrown,
                        ),
                    )
        return errors

    def _infer_expression_type(
        self,
        expression: Expression,
        env: dict[str, TypeReference],
        functions: dict[str, FunctionDeclaration],
        types: dict[str, TypeDeclaration],
    ) -> TypeReference | None:
        if type(expression) is LiteralExpression:
            return TypeReference(expression.type)
        if type(expression) is CatchExpression:
            return self._infer_expression_type(expression.call, env, functions, types)
        if type(expression) is VariableExpression:
            return self._infer_name_type(expression.name, env, types)
        if isinstance(expression, MemberExpression):
            owner = self._infer_expression_type(
                expression.target, env, functions, types
            )
            if owner is None:
                return None
            declaration = types.get(
                self._type_name(self._element_type(owner))
            )
            if declaration is None:
                return None
            field = next(
                (
                    field
                    for field in getattr(declaration, 'fields', [])
                    if field.name == expression.member
                ),
                None,
            )
            return None if field is None else field.type
        if type(expression) is FunctionCall:
            if not expression.function_name:
                if not isinstance(expression.callee, MemberExpression):
                    return None
                owner = self._infer_expression_type(
                    expression.callee.target, env, functions, types
                )
                if owner is None:
                    return None
                declaration = types.get(
                    self._type_name(self._element_type(owner))
                )
                if declaration is None:
                    return None
                method = next(
                    (
                        method
                        for method in declaration.methods
                        if method.name == expression.callee.member
                    ),
                    None,
                )
                return None if method is None else method.return_type
            if expression.function_name == 'len':
                return TypeReference('i32')
            if expression.function_name in {'sizeof', 'alignof'}:
                return TypeReference('usize')
            if is_builtin_type(expression.function_name):
                return TypeReference(expression.function_name)
            if '.' in expression.function_name:
                receiver_name, method_name = expression.function_name.rsplit('.', 1)
                receiver_type = self._infer_name_type(receiver_name, env, types)
                if receiver_type is None:
                    return None
                type_decl = types.get(self._type_name(self._element_type(receiver_type)))
                if type_decl is None:
                    return None
                method = next((method for method in type_decl.methods if method.name == method_name), None)
                return None if method is None else method.return_type
            declaration = functions.get(expression.function_name)
            return None if declaration is None else declaration.return_type
        if type(expression) is IndexExpression:
            target_type = self._infer_expression_type(expression.target, env, functions, types)
            return None if target_type is None else self._element_type(target_type)
        if type(expression) is SliceExpression:
            target_type = self._infer_expression_type(expression.target, env, functions, types)
            return None if target_type is None else TypeReference(self._element_type(target_type).name, is_slice=True)
        if type(expression) is BorrowExpression:
            inner_type = self._infer_expression_type(expression.expr, env, functions, types)
            if inner_type is None:
                return None
            borrowed = copy.deepcopy(inner_type)
            borrowed.borrow = expression.mode
            return borrowed
        if type(expression) is UnaryExpression:
            return self._infer_expression_type(expression.expr, env, functions, types)
        if type(expression) is CompositeExpression:
            if expression.operator in {'==', '!=', '<', '>', '<=', '>='}:
                return TypeReference('bool')
            return self._infer_expression_type(expression.left, env, functions, types)
        if type(expression) is FormattedStringExpression:
            return TypeReference('str')
        if type(expression) is StructLiteralExpression:
            return expression.type_ref
        return None

    def _distribute_errors(
        self, raised: list[TypeReference], catches: list[CatchClause]
    ) -> tuple[list[TypeReference], list[list[TypeReference]]]:
        """Each error goes to the first handler that catches it: the errors no
        handler catches, and those each handler receives, which its `rethrow`
        raises."""
        remaining = list(raised)
        received: list[list[TypeReference]] = []
        for catch in catches:
            names = {self._type_name(error) for error in catch.error_types}
            caught = [
                error for error in remaining
                if not catch.error_types or self._type_name(error) in names
            ]
            received.append([copy.deepcopy(error) for error in caught])
            remaining = [error for error in remaining if error not in caught]
        return remaining, received

    def _infer_raises_from_expression(
        self,
        expression: Expression,
        env: dict[str, TypeReference],
        functions: dict[str, FunctionDeclaration],
        types: dict[str, TypeDeclaration],
        errors: list[TypeReference],
    ) -> None:
        if type(expression) is FunctionCall:
            self._infer_raises_from_call(expression, env, functions, types, errors)
        elif type(expression) is CatchExpression:
            call_errors: list[TypeReference] = []
            self._infer_raises_from_expression(expression.call, env, functions, types, call_errors)
            remaining, _ = self._distribute_errors(call_errors, expression.arms)
            self._merge_inferred_errors(errors, remaining)
            for arm in expression.arms:
                arm_env = dict(env)
                if arm.name is not None:
                    arm_env[arm.name] = arm.error_types[0]
                if arm.value is not None:
                    self._infer_raises_from_expression(arm.value, arm_env, functions, types, errors)
                self._merge_inferred_errors(errors, self._infer_raises_from_statements(
                    arm.body, arm_env, functions, types,
                ))
        elif isinstance(expression, MemberExpression):
            self._infer_raises_from_expression(
                expression.target, env, functions, types, errors
            )
        elif type(expression) is CompositeExpression:
            self._infer_raises_from_expression(expression.left, env, functions, types, errors)
            self._infer_raises_from_expression(expression.right, env, functions, types, errors)
        elif type(expression) is FormattedStringExpression:
            for part in expression.parts:
                if isinstance(part, Expression):
                    self._infer_raises_from_expression(part, env, functions, types, errors)
        elif type(expression) is StructLiteralExpression:
            for field in expression.fields:
                self._infer_raises_from_expression(field.expr, env, functions, types, errors)
        elif type(expression) is ArrayLiteralExpression:
            for element in expression.elements:
                self._infer_raises_from_expression(element, env, functions, types, errors)
        elif type(expression) is ArrayRepeatExpression:
            self._infer_raises_from_expression(expression.value, env, functions, types, errors)
        elif type(expression) is BorrowExpression:
            self._infer_raises_from_expression(expression.expr, env, functions, types, errors)
        elif type(expression) is UnaryExpression:
            self._infer_raises_from_expression(expression.expr, env, functions, types, errors)
        elif type(expression) is IndexExpression:
            self._infer_raises_from_expression(expression.target, env, functions, types, errors)
            self._infer_raises_from_expression(expression.index, env, functions, types, errors)
        elif type(expression) is SliceExpression:
            self._infer_raises_from_expression(expression.target, env, functions, types, errors)
            if expression.start is not None:
                self._infer_raises_from_expression(expression.start, env, functions, types, errors)
            if expression.end is not None:
                self._infer_raises_from_expression(expression.end, env, functions, types, errors)

    def _infer_raises_from_call(
        self,
        call: FunctionCall,
        env: dict[str, TypeReference],
        functions: dict[str, FunctionDeclaration],
        types: dict[str, TypeDeclaration],
        errors: list[TypeReference],
    ) -> None:
        for argument in call.parameters:
            self._infer_raises_from_expression(argument, env, functions, types, errors)

        if not call.function_name and isinstance(call.callee, MemberExpression):
            self._infer_raises_from_expression(
                call.callee.target, env, functions, types, errors
            )
            receiver_type = self._infer_expression_type(
                call.callee.target, env, functions, types
            )
            if receiver_type is None or receiver_type.pointer_mode is not None:
                return
            type_decl = types.get(
                self._type_name(self._element_type(receiver_type))
            )
            if type_decl is None:
                return
            method = next((
                method for method in type_decl.methods
                if method.name == call.callee.member
                or (
                    call.interface_name == method.interface_name
                    and method.source_name == call.callee.member
                )
            ), None)
            if method is not None:
                self._merge_inferred_errors(errors, method.raises)
            return

        if call.function_name in {'sizeof', 'alignof', 'len'} or is_builtin_type(call.function_name):
            return
        if '.' in call.function_name:
            receiver_name, method_name = call.function_name.rsplit('.', 1)
            receiver_type = self._infer_name_type(receiver_name, env, types)
            if receiver_type is None:
                return
            type_decl = types.get(self._type_name(self._element_type(receiver_type)))
            if type_decl is None:
                return
            method = next(
                (
                    method for method in type_decl.methods
                    if method.name == method_name
                    or (
                        call.interface_name == method.interface_name
                        and method.source_name == method_name
                    )
                ),
                None,
            )
            if method is not None:
                self._merge_inferred_errors(errors, method.raises)
            return

        declaration = functions.get(call.function_name)
        if declaration is not None:
            self._merge_inferred_errors(errors, declaration.raises)

    def _infer_name_type(
        self,
        name: str,
        env: dict[str, TypeReference],
        types: dict[str, TypeDeclaration],
    ) -> TypeReference | None:
        parts = name.split('.')
        if not parts:
            return None
        current = env.get(parts[0])
        if current is None:
            return None
        for field_name in parts[1:]:
            type_decl = types.get(self._type_name(self._element_type(current)))
            if type_decl is None:
                return None
            field = next((field for field in type_decl.fields if field.name == field_name), None)
            if field is None:
                return None
            current = field.type
        return current

    def _merge_inferred_errors(
        self, target: list[TypeReference], source: Iterable[TypeReference]
    ) -> None:
        for error in source:
            self._add_inferred_error(target, self._type_name(error))

    def _add_inferred_error(self, target: list[TypeReference], name: str) -> None:
        if name not in self._raise_names(target):
            target.append(TypeReference(name))

    def _raise_names(self, raises: Iterable[TypeReference]) -> list[str]:
        return [self._type_name(error) for error in raises]

    def _runtime_variable_declaration(
        self, declaration: VariableDeclaration, scope: CompileTimeScope
    ) -> VariableDeclaration:
        runtime_type = self._apply_type_reference(declaration.type, scope)
        if self._is_type_type(runtime_type):
            raise CompileTimeError(f'Type variable "{declaration.name}" must be marked comptime.')
        if self._is_void_type(runtime_type):
            raise CompileTimeError(f'Variable "{declaration.name}" cannot have type "void".')
        return VariableDeclaration(
            declaration.name,
            runtime_type,
            declaration.expr,
            constructor_args=copy.deepcopy(declaration.constructor_args),
            public=declaration.public,
        )

    def _runtime_type_declaration(self, declaration: TypeDeclaration, scope: CompileTimeScope) -> TypeDeclaration:
        return TypeDeclaration(
            declaration.name,
            [self._runtime_variable_declaration(field, scope) for field in declaration.fields],
            methods=[
                self._runtime_method_declaration(
                    method,
                    scope,
                    owner_type=TypeReference(declaration.name),
                    owner_source_name=declaration.name,
                )
                for method in declaration.methods
            ],
            public=declaration.public,
        )

    def _runtime_method_declaration(
        self,
        declaration: FunctionDeclaration,
        scope: CompileTimeScope,
        owner_type: TypeReference | None = None,
        owner_source_name: str | None = None,
        type_constraints: dict[str, set[str]] | None = None,
    ) -> FunctionDeclaration:
        if declaration.comptime:
            raise CompileTimeFeatureNotImplemented('Comptime methods are not implemented yet.')
        if any(parameter.comptime for parameter in declaration.parameters):
            raise CompileTimeFeatureNotImplemented(
                'Comptime method parameters are not implemented yet.'
            )
        if declaration.name == 'init' and not self._is_void_type(declaration.return_type):
            raise CompileTimeError('Method "init" must have type "void".')

        body_scope = CompileTimeScope(scope)
        body_scope.runtime_names.update(parameter.name for parameter in declaration.parameters)
        body_scope.runtime_names.add('self')
        return_type = self._apply_type_reference(declaration.return_type, body_scope)
        previous_dispatch = self.active_interface_dispatch
        previous_constraints = self.active_type_constraints
        self.active_type_constraints = dict(type_constraints or {})
        self.active_interface_dispatch = {
            **previous_dispatch,
            **{
                parameter.name: set(type_constraints[parameter.type.name])
                for parameter in declaration.parameters
                if type_constraints and parameter.type.name in type_constraints
            },
        }
        try:
            body = self._apply_statements(declaration.body, body_scope)
        finally:
            self.active_interface_dispatch = previous_dispatch
            self.active_type_constraints = previous_constraints
        self._validate_returns(declaration.name, return_type, body)
        return FunctionDeclaration(
            declaration.name,
            [self._runtime_variable_declaration(parameter, scope) for parameter in declaration.parameters],
            body,
            return_type=return_type,
            raises=self._apply_raises_clause(declaration.raises, body_scope),
            raises_inferred=declaration.raises_inferred,
            self_parameter=self._runtime_method_self_parameter(
                declaration.self_parameter, scope, owner_type, owner_source_name
            ),
            public=declaration.public,
            module_name=declaration.module_name,
            source_name=declaration.source_name,
            imports=list(declaration.imports),
            qualified_imports=list(declaration.qualified_imports),
            interface_name=declaration.interface_name,
            synthetic=declaration.synthetic,
            unsafe=declaration.unsafe,
            span=declaration.span,
        )

    def _runtime_method_self_parameter(
        self,
        parameter: VariableDeclaration | None,
        scope: CompileTimeScope,
        owner_type: TypeReference | None,
        owner_source_name: str | None,
    ) -> VariableDeclaration | None:
        if parameter is None:
            raise CompileTimeError('Method declarations must declare an explicit self parameter.')
        parameter = copy.deepcopy(parameter)
        if (
            owner_type is not None
            and owner_source_name is not None
            and parameter.type.name in {'self', owner_source_name}
            and not parameter.type.arguments
            and parameter.type.array_size is None
            and not parameter.type.is_slice
        ):
            parameter.type.name = owner_type.name
            parameter.type.arguments = list(owner_type.arguments)
        return self._runtime_variable_declaration(parameter, scope)

    def _validate_returns(
        self, function_name: str, return_type: TypeReference, body: Iterable[Statement]
    ) -> None:
        for statement in body:
            if type(statement) is Return:
                if statement.expr is None and not self._is_void_type(return_type):
                    raise CompileTimeError(
                        f'Function "{function_name}" must return a value of type "{self._type_name(return_type)}".'
                    )
                if statement.expr is not None and self._is_void_type(return_type):
                    raise CompileTimeError(
                        f'Void function "{function_name}" cannot return a value.'
                    )
            elif type(statement) is If:
                for branch in statement.branches:
                    self._validate_returns(function_name, return_type, branch.body)
                if statement.else_body is not None:
                    self._validate_returns(function_name, return_type, statement.else_body)
            elif type(statement) in {Block, UnsafeBlock, While}:
                self._validate_returns(function_name, return_type, statement.body)
            elif type(statement) is For:
                self._validate_returns(function_name, return_type, statement.body)
            elif type(statement) is Defer:
                self._validate_returns(function_name, return_type, statement.body)
            elif type(statement) is Try:
                self._validate_returns(function_name, return_type, statement.body)
                for catch in statement.catches:
                    self._validate_returns(function_name, return_type, catch.body)

    def _reject_unsupported_comptime_type_features(self, declaration: TypeDeclaration) -> None:
        comptime_fields = [
            field.name
            for field in getattr(declaration, 'fields', [])
            if field.comptime
        ]
        if comptime_fields:
            names = ', '.join(comptime_fields)
            raise CompileTimeFeatureNotImplemented(
                f'Comptime fields are not implemented yet: {names}.'
            )

        comptime_methods = [method.name for method in declaration.methods if method.comptime]
        if comptime_methods:
            names = ', '.join(comptime_methods)
            raise CompileTimeFeatureNotImplemented(
                f'Comptime methods are not implemented yet: {names}.'
            )

        methods_with_comptime_parameters = [
            method.name
            for method in declaration.methods
            if any(parameter.comptime for parameter in method.parameters)
        ]
        if methods_with_comptime_parameters:
            names = ', '.join(methods_with_comptime_parameters)
            raise CompileTimeFeatureNotImplemented(
                f'Comptime method parameters are not implemented yet: {names}.'
            )

    def _type_declaration_for(self, type_ref: TypeReference) -> TypeDeclaration:
        type_name = self._type_name(type_ref)
        declaration = self.types.get(type_name)
        if declaration is None or declaration.parameters:
            raise CompileTimeFeatureNotImplemented(
                f'Comptime type "{type_name}" is not implemented yet.'
            )
        return declaration

    def _method_declaration_for(
        self, type_decl: TypeDeclaration, method_name: str
    ) -> FunctionDeclaration:
        method = next((method for method in type_decl.methods if method.name == method_name), None)
        if method is None:
            raise CompileTimeError(f'Type "{type_decl.name}" has no method "{method_name}".')
        return method

    def _type_name(self, type_ref: TypeReference) -> str:
        if type_ref.arguments:
            raise CompileTimeError(f'Unresolved generic type "{type_ref.name}".')
        return self._type_key(type_ref)

    def _expression_label(self, expression: Expression) -> str:
        if type(expression) is VariableExpression:
            return expression.name
        if type(expression) is LiteralExpression:
            return str(expression.value)
        if type(expression) is IndexExpression:
            return f'{self._expression_label(expression.target)}[{self._expression_label(expression.index)}]'
        if type(expression) is SliceExpression:
            start = '' if expression.start is None else self._expression_label(expression.start)
            end = '' if expression.end is None else self._expression_label(expression.end)
            return f'{self._expression_label(expression.target)}[{start}..{end}]'
        if type(expression) is BorrowExpression:
            return f'&{expression.mode} {self._expression_label(expression.expr)}'
        if type(expression) is StructLiteralExpression:
            fields = ', '.join(
                f'{field.name} = {self._expression_label(field.expr)}'
                for field in expression.fields
            )
            return f'{self._type_name(expression.type_ref)} {{{fields}}}'
        if type(expression) is ArrayLiteralExpression:
            return '[' + ', '.join(self._expression_label(item) for item in expression.elements) + ']'
        if type(expression) is ArrayRepeatExpression:
            return f'[{self._expression_label(expression.value)}; {self._expression_label(expression.count)}]'
        return '<expr>'

    def _is_type_type(self, type_ref: TypeReference) -> bool:
        return (
            type_ref.name == 'type'
            and not type_ref.arguments
            and type_ref.array_size is None
            and not type_ref.is_slice
            and type_ref.borrow is None
            and type_ref.pointer_mode is None
        )

    def _is_void_type(self, type_ref: TypeReference) -> bool:
        return self._type_name(type_ref) == 'void'

    def _is_str_type(self, type_ref: TypeReference) -> bool:
        return self._type_name(type_ref) == 'str'

    def _is_struct_type(self, type_ref: TypeReference) -> bool:
        type_name = self._type_name(type_ref)
        declaration = self.types.get(type_name)
        return (
            type(declaration) is TypeDeclaration
            and not declaration.parameters
            and not declaration.extern
        )

    def _is_opaque_comptime_type(self, type_ref: TypeReference) -> bool:
        declaration = self.types.get(type_ref.name)
        return (
            type(declaration) is TypeDeclaration
            and declaration.extern
            and type_ref.borrow is not None
        )


class CompileTimeExecutor(ExecutionEngine[LiteralExpression, CompileTimeScope]):
    LOOP_ITERATION_LIMIT = CompileTimePass.LOOP_ITERATION_LIMIT

    def __init__(self, compile_time_pass: CompileTimePass) -> None:
        self.compile_time_pass = compile_time_pass
        self.caught_errors: list[ComptimeRaisedError] = []
        self.lexical_depth = 0
        # The enclosing `try` bodies being executed.
        self.handler_depth = 0
        # Set while binding a sized `&out` argument, which need not hold a value.
        self.assigning_borrow = False

    def propagates_errors(self) -> bool:
        """Whether an error leaving the current code can still be caught: by a
        `try` around it or within the enclosing comptime block, whose entry
        reports it otherwise. Outside both, it is reported where it escapes."""
        return bool(self.lexical_depth or self.handler_depth)

    def _execute_statement(self, statement, scope, allow_return):
        if isinstance(statement, Block):
            self.compile_time_pass._validate_lexical_block(statement)
            self.lexical_depth += 1
            try:
                return self._execute_block(statement.body, scope, allow_return)
            finally:
                self.lexical_depth -= 1
        if type(statement) in {FunctionCall, CatchExpression}:
            self._eval_expression(statement, scope)
            return None
        return super()._execute_statement(statement, scope, allow_return)

    def _allows_comptime_statement(self, statement: Statement, scope: CompileTimeScope) -> bool:
        return True

    def _child_scope(self, scope: CompileTimeScope) -> CompileTimeScope:
        return CompileTimeScope(scope)

    def _execute_block(self, statements, scope, allow_return):
        child = self._child_scope(scope)
        return self._execute_owned_statements(statements, child, allow_return)

    def _defer(self, statement: Defer, scope: CompileTimeScope) -> None:
        scope.deferred.append(statement)

    def _run_deferred(self, scope: CompileTimeScope, raised: bool) -> None:
        while scope.deferred:
            statement = scope.deferred.pop()
            if not statement.on_error or raised:
                self._execute_block(statement.body, scope, allow_return=False)

    def _execute_owned_statements(self, statements, child, allow_return):
        raised = False
        try:
            returned = self._execute_statements(statements, child, allow_return)
        except ComptimeRaisedError:
            raised = True
            raise
        finally:
            self._run_deferred(child, raised)
        return returned

    def _eval_expression(self, expression, scope):
        if type(expression) is CatchExpression:
            return self._eval_catch_expression(expression, scope)
        variant = self.compile_time_pass._generic_variant_expression(expression)
        if variant is not None:
            return self._eval_enum_variant(variant, scope)
        if isinstance(expression, MemberExpression):
            field = self._member_cell(expression, scope)
            _require_assigned(field, _place_label(expression))
            return _clone_comptime_literal(field)
        return super()._eval_expression(expression, scope)

    def _is_comptime_place(self, expression: Expression) -> bool:
        if isinstance(expression, VariableExpression):
            return True
        if isinstance(expression, (MemberExpression, IndexExpression)):
            return self._is_comptime_place(expression.target)
        return False

    def _receiver_cell(
        self, expression: Expression, scope: CompileTimeScope
    ) -> LiteralExpression:
        if self._is_comptime_place(expression):
            return self._assignment_cell(expression, scope)
        return self._eval_expression(expression, scope)

    def _member_cell(
        self, expression: MemberExpression, scope: CompileTimeScope, *, writing: bool = False
    ) -> LiteralExpression:
        target = self._receiver_cell(expression.target, scope)
        if isinstance(target.value, ComptimeBorrowValue) and target.value.cell is not None:
            if writing and not target.value.mutable:
                raise CompileTimeError('Cannot assign through a read-only comptime borrow.')
            target = target.value.cell
        if type(target.value) is ComptimeUnassigned:
            label = _place_label(expression.target)
            if writing:
                raise CompileTimeError(
                    f'Cannot assign part of "{label}" because it is uninitialized; '
                    'initialize it as a whole.'
                )
            raise CompileTimeError(f'Cannot use "{label}" because it is uninitialized.')
        if not isinstance(target.value, ComptimeStructValue):
            raise CompileTimeError(
                f'Cannot access member "{expression.member}" on comptime value of type "{target.type}".',
                expression.span,
            )
        field = target.value.fields.get(expression.member)
        if field is None:
            raise CompileTimeError(
                f'Unknown comptime field "{expression.member}".', expression.member_span
            )
        return field


    def _adapt_literal_operands(
        self, expression: CompositeExpression, left: LiteralExpression, right: LiteralExpression
    ) -> tuple[LiteralExpression, LiteralExpression]:
        """A numeric literal operand takes the other operand's type, as at runtime (D20)."""
        operands = [left, right]
        for index, (node, other) in enumerate(((expression.left, right), (expression.right, left))):
            if type(node) is not LiteralExpression or type(other.value) not in {int, float}:
                continue
            target = adapted_literal_type(expression.operator, node.type, other.type, index == 1)
            if target is None:
                continue
            try:
                value = cast_builtin_value(operands[index].value, target, source_type=node.type)
            except (TypeError, ValueError, OverflowError) as err:
                raise CompileTimeError(f'Literal {node.value} does not fit type "{target}".') from err
            operands[index] = LiteralExpression(value, target)
        return operands[0], operands[1]

    def _execute_variable_declaration(
        self, declaration: VariableDeclaration, scope: CompileTimeScope
    ) -> None:
        runtime_type = self.compile_time_pass._apply_type_reference(declaration.type, scope)
        if declaration.expr is None:
            value = self.compile_time_pass._declared_comptime_value(declaration, runtime_type, scope)
        else:
            value = self._eval_expression(declaration.expr, scope)
            value = LiteralExpression(
                self.compile_time_pass._cast_comptime(
                    value.value, runtime_type, source_type=value.type
                ),
                self.compile_time_pass._type_name(runtime_type),
            )
        scope.declare(declaration.name, value)
        if declaration.constructor_args is not None:
            self.compile_time_pass._eval_comptime_method_call(
                FunctionCall(f'{declaration.name}.init', declaration.constructor_args),
                scope,
            )

    def _execute_assignment(
        self, assignment: Assignment, scope: CompileTimeScope
    ) -> None:
        target = (
            None
            if type(assignment.name) is str
            else self._assignment_cell(assignment.name, scope)
        )
        if type(assignment.name) is str:
            current = scope.get(assignment.name, writing=True)
            if current is None:
                raise CompileTimeError(
                    f'Comptime assignment targets unknown variable "{assignment.name}".'
                )
            if current.type == 'type':
                raise CompileTimeError(
                    f'Computed type binding "{assignment.name}" is immutable.'
                )

        value = self._eval_expression(assignment.expr, scope)
        if type(assignment.name) is str:
            current = scope.get(assignment.name, writing=True)
            assert current is not None

            if isinstance(current.value, ComptimeBorrowValue):
                if not current.value.mutable:
                    raise CompileTimeError('Cannot assign through a read-only comptime borrow.')
                target = current.value.element_cell(0)
                target_type = self.compile_time_pass._literal_type_reference(target)
                target.value = self.compile_time_pass._cast_comptime(
                    value.value, target_type, source_type=value.type
                )
                target.type = self.compile_time_pass._type_name(target_type)
                return

            current_type = self.compile_time_pass._literal_type_reference(current)
            replacement = self.compile_time_pass._cast_comptime(
                value.value, current_type, source_type=value.type
            )
            scope.assign(
                assignment.name,
                LiteralExpression(
                    replacement,
                    self.compile_time_pass._type_name(current_type),
                ),
            )
            return

        assert target is not None
        target_type = self.compile_time_pass._literal_type_reference(target)
        target.value = self.compile_time_pass._cast_comptime(
            value.value, target_type, source_type=value.type
        )
        target.type = self.compile_time_pass._type_name(target_type)

    def _execute_print(self, statement: Print, scope: CompileTimeScope) -> None:
        self.compile_time_pass._eval_comptime_print(statement, scope)

    def _execute_type_declaration(
        self, declaration: TypeDeclaration, scope: CompileTimeScope
    ) -> None:
        raise CompileTimeFeatureNotImplemented(
            'Comptime execution of TypeDeclaration statements is not implemented yet.'
        )
    def _execute_function_declaration(
        self, declaration: FunctionDeclaration, scope: CompileTimeScope
    ) -> None:
        raise CompileTimeFeatureNotImplemented(
            'Comptime execution of FunctionDeclaration statements is not implemented yet.'
        )

    def _execute_raise(self, statement: Raise, scope: CompileTimeScope) -> None:
        payload = self._eval_expression(statement.expr, scope)
        raise ComptimeRaisedError(payload.type, copy.deepcopy(payload))

    def _execute_rethrow(self, statement: Rethrow, scope: CompileTimeScope) -> None:
        if not self.caught_errors:
            raise CompileTimeError('rethrow used outside of a catch block.')
        raise self.caught_errors[-1]

    def _execute_try(
        self, statement: Try, scope: CompileTimeScope, allow_return: bool
    ):
        try:
            self.handler_depth += 1
            try:
                return self._execute_block(statement.body, scope, allow_return)
            finally:
                self.handler_depth -= 1
        except ComptimeRaisedError as err:
            for catch in statement.catches:
                if self._catch_matches_error(catch, err):
                    catch_scope = self._child_scope(scope)
                    if catch.name is not None:
                        catch_scope.declare(catch.name, copy.deepcopy(err.payload))
                    self.caught_errors.append(err)
                    try:
                        if self.lexical_depth:
                            return self._execute_owned_statements(catch.body, catch_scope, allow_return)
                        return self._execute_statements(catch.body, catch_scope, allow_return)
                    finally:
                        self.caught_errors.pop()
            if self.propagates_errors():
                raise
            raise CompileTimeError(f'Unhandled comptime error "{err.type_name}".') from err

    def _eval_catch_expression(self, expression: CatchExpression, scope: CompileTimeScope):
        """The call's value, or the fallback of the first arm for its error."""
        try:
            self.handler_depth += 1
            try:
                return self._eval_expression(expression.call, scope)
            finally:
                self.handler_depth -= 1
        except ComptimeRaisedError as err:
            for arm in expression.arms:
                if not self._catch_matches_error(arm, err):
                    continue
                arm_scope = self._child_scope(scope)
                if arm.name is not None:
                    arm_scope.declare(arm.name, copy.deepcopy(err.payload))
                if arm.value is not None:
                    return self._eval_expression(arm.value, arm_scope)
                returned = self._execute_owned_statements(arm.body, arm_scope, allow_return=True)
                if returned is not None:
                    raise ComptimeArmReturn(returned.value, arm.span) from None
                raise CompileTimeError('A catch expression arm ended without a value.', arm.span)
            if self.propagates_errors():
                raise
            raise CompileTimeError(f'Unhandled comptime error "{err.type_name}".') from err

    def _catch_matches_error(self, catch: CatchClause, err: ComptimeRaisedError) -> bool:
        return not catch.error_types or any(
            error.name == err.type_name for error in catch.error_types
        )

    def _eval_literal(
        self, literal: LiteralExpression, scope: CompileTimeScope
    ) -> LiteralExpression:
        return _clone_comptime_literal(literal)

    def _eval_variable(
        self, variable: VariableExpression, scope: CompileTimeScope
    ) -> LiteralExpression:
        value = scope.get(variable.name)
        if value is not None:
            if value.type == 'type':
                raise CompileTimeError(f'Cannot use type "{variable.name}" as a value.')
            if (
                isinstance(value.value, ComptimeBorrowValue)
                and value.value.array is None
                and value.value.cell is not None
            ):
                _require_assigned(value.value.cell, variable.name)
                return _clone_comptime_literal(value.value.cell)
            _require_assigned(value, variable.name)
            return _clone_comptime_literal(value)
        if scope.contains_root(variable.name):
            raise CompileTimeError(
                f'Cannot read comptime value "{variable.name}" as a value.'
            )
        if '.' in variable.name:
            type_name, variant_name = variable.name.rsplit('.', 1)
            declaration = self.compile_time_pass.types.get(type_name)
            if type(declaration) is EnumDeclaration:
                found = next(
                    ((index, variant) for index, variant in enumerate(declaration.variants)
                     if variant.name == variant_name and not variant.parameters),
                    None,
                )
                if found is not None:
                    discriminant, variant = found
                    return LiteralExpression(
                        ComptimeEnumValue(
                            TypeReference(type_name), variant.name, discriminant, []
                        ),
                        type_name,
                    )
        raise CompileTimeError(f'Comptime expression references runtime name "{variable.name}".')

    def _eval_function_call(
        self, function_call: FunctionCall, scope: CompileTimeScope
    ) -> LiteralExpression:
        if function_call.function_name == 'len':
            return self.compile_time_pass._eval_comptime_len_function_call(function_call, scope)
        if is_builtin_type(function_call.function_name):
            return self.compile_time_pass._eval_comptime_builtin_conversion(
                function_call, scope
            )
        return self.compile_time_pass._eval_comptime_method_call(function_call, scope)

    def _eval_formatted_string(
        self, expression: FormattedStringExpression, scope: CompileTimeScope
    ) -> LiteralExpression:
        parts: list[str] = []
        for part in expression.parts:
            if type(part) is str:
                parts.append(part)
            else:
                parts.append(
                    self.compile_time_pass._format_comptime_value(
                        self._eval_expression(part, scope)
                    )
                )
        return LiteralExpression(''.join(parts), 'str')

    def _eval_borrow(
        self, expression: BorrowExpression, scope: CompileTimeScope
    ) -> LiteralExpression:
        mutable = borrow_mode_can_write(expression.mode)
        if type(expression.expr) is SliceExpression:
            return self._slice_borrow_from_expression(expression.expr, scope, expression.mode)
        if type(expression.expr) is IndexExpression:
            return self._index_borrow_from_expression(expression.expr, scope, expression.mode)
        if type(expression.expr) is not VariableExpression:
            raise CompileTimeError('Cannot borrow a comptime temporary value.')

        target = scope.get(expression.expr.name)
        if target is None:
            raise CompileTimeError(
                f'Comptime borrow references runtime name "{expression.expr.name}".'
            )
        if self.assigning_borrow:
            # A sized `&out` argument may hold no value; the callee assigns it.
            self.compile_time_pass._open_for_assignment(target)
        elif type(target.value) is not ComptimeBorrowValue:
            _require_assigned(target, expression.expr.name)
        if type(target.value) is ComptimeBorrowValue:
            if mutable and not target.value.mutable:
                raise CompileTimeError('Cannot create a writable borrow from a read-only borrow.')
            type_ref = copy.deepcopy(target.value.type_ref)
            type_ref.borrow = expression.mode
            return LiteralExpression(target.value.as_type(type_ref), self.compile_time_pass._type_name(type_ref))
        if type(target.value) is ComptimeArrayValue:
            type_ref = self.compile_time_pass._array_type(target.value)
            type_ref.borrow = expression.mode
            return LiteralExpression(
                ComptimeBorrowValue(
                    copy.deepcopy(type_ref),
                    mutable,
                    array=target.value,
                    start=0,
                    length=len(target.value.elements),
                ),
                self.compile_time_pass._type_name(type_ref),
            )

        target_type = self.compile_time_pass._literal_type_reference(target)
        target_type.borrow = expression.mode
        return LiteralExpression(
            ComptimeBorrowValue(copy.deepcopy(target_type), mutable, cell=target),
            self.compile_time_pass._type_name(target_type),
        )

    def _eval_index(
        self, expression: IndexExpression, scope: CompileTimeScope
    ) -> LiteralExpression:
        target = self._storage_value(expression.target, scope)
        _require_assigned(target, _place_label(expression.target))
        index = self._index_value(expression.index, scope)
        return copy.deepcopy(self._indexed_cell(target, index))

    def _eval_slice(
        self, expression: SliceExpression, scope: CompileTimeScope
    ) -> LiteralExpression:
        return self._slice_borrow_from_expression(expression, scope, 'in')

    def _eval_array_literal(
        self, expression: ArrayLiteralExpression, scope: CompileTimeScope
    ) -> LiteralExpression:
        return LiteralExpression(
            ComptimeArrayValue(None, [self._eval_expression(item, scope) for item in expression.elements]),
            '<array literal>',
        )

    def _eval_array_repeat(
        self, expression: ArrayRepeatExpression, scope: CompileTimeScope
    ) -> LiteralExpression:
        value = self._eval_expression(expression.value, scope)
        count = self.compile_time_pass._array_size_value(expression.count, scope)
        return LiteralExpression(
            ComptimeArrayValue(None, [copy.deepcopy(value) for _ in range(count)]),
            '<array literal>',
        )

    def _eval_struct_literal(
        self, expression: StructLiteralExpression, scope: CompileTimeScope
    ) -> LiteralExpression:
        type_ref = self.compile_time_pass._apply_type_reference(expression.type_ref, scope)
        type_decl = self.compile_time_pass._type_declaration_for(type_ref)
        initializers: dict[str, Expression] = {}
        for field in expression.fields:
            if field.name in initializers:
                raise CompileTimeError(
                    f'Struct literal for "{self.compile_time_pass._type_name(type_ref)}" has duplicate field "{field.name}".'
                )
            initializers[field.name] = field.expr
        fields: dict[str, LiteralExpression] = {}
        for field in type_decl.fields:
            initializer = initializers.get(field.name)
            if initializer is None:
                raise CompileTimeError(
                    f'Struct literal for "{self.compile_time_pass._type_name(type_ref)}" is missing field "{field.name}".'
                )
            field_type = self.compile_time_pass._apply_type_reference(field.type, scope)
            value = self._eval_expression(initializer, scope)
            fields[field.name] = LiteralExpression(
                self.compile_time_pass._cast_comptime(
                    value.value, field_type, source_type=value.type
                ),
                self.compile_time_pass._type_name(field_type),
            )

        extras = [name for name in initializers if name not in fields]
        if extras:
            raise CompileTimeError(
                f'Type "{self.compile_time_pass._type_name(type_ref)}" has no field "{extras[0]}".'
            )
        return LiteralExpression(
            ComptimeStructValue(copy.deepcopy(type_ref), fields),
            self.compile_time_pass._type_name(type_ref),
        )

    def _eval_enum_variant(
        self, expression: EnumVariantExpression, scope: CompileTimeScope
    ) -> LiteralExpression:
        type_ref = self.compile_time_pass._apply_type_reference(
            expression.type_ref, scope
        )
        declaration = self.compile_time_pass.types.get(
            self.compile_time_pass._type_name(type_ref)
        )
        if type(declaration) is not EnumDeclaration:
            raise CompileTimeError(
                f'Unknown comptime union "{self.compile_time_pass._type_name(type_ref)}".'
            )
        found = next(
            (
                (index, variant)
                for index, variant in enumerate(declaration.variants)
                if variant.name == expression.variant_name
            ),
            None,
        )
        if found is None:
            raise CompileTimeError(
                f'Union "{declaration.name}" has no variant "{expression.variant_name}".'
            )
        discriminant, variant = found
        arguments = expression.arguments or []
        if len(arguments) != len(variant.parameters):
            raise CompileTimeError(
                f'Variant "{declaration.name}.{variant.name}" expects '
                f'{len(variant.parameters)} argument(s), got {len(arguments)}.'
            )
        fields = []
        for argument, parameter in zip(arguments, variant.parameters):
            value = self._eval_expression(argument, scope)
            fields.append(LiteralExpression(
                self.compile_time_pass._cast_comptime(
                    value.value, parameter.type, source_type=value.type
                ),
                self.compile_time_pass._type_name(parameter.type),
            ))
        return LiteralExpression(
            ComptimeEnumValue(
                copy.deepcopy(type_ref), variant.name, discriminant, fields
            ),
            self.compile_time_pass._type_name(type_ref),
        )

    def _assignment_cell(self, target: Expression, scope: CompileTimeScope) -> LiteralExpression:
        if isinstance(target, MemberExpression):
            return self._member_cell(target, scope, writing=True)
        if type(target) is IndexExpression:
            indexed = self._storage_value(target.target, scope)
            if type(indexed.value) is ComptimeUnassigned:
                raise CompileTimeError(
                    f'Cannot assign part of "{_place_label(target.target)}" because it is '
                    'uninitialized; initialize it as a whole.'
                )
            index = self._index_value(target.index, scope)
            return self._indexed_cell(indexed, index, require_mutable=True)
        if type(target) is VariableExpression:
            value = scope.get(target.name)
            if value is None:
                raise CompileTimeError(f'Unknown comptime assignment target "{target.name}".')
            return value
        raise CompileTimeError(f'Unsupported comptime assignment target "{type(target).__name__}".')

    def _storage_value(self, expression: Expression, scope: CompileTimeScope) -> LiteralExpression:
        if type(expression) is VariableExpression:
            value = scope.get(expression.name)
            if value is None:
                raise CompileTimeError(f'Comptime expression references runtime name "{expression.name}".')
            return value
        if type(expression) is IndexExpression:
            indexed = self._storage_value(expression.target, scope)
            index = self._index_value(expression.index, scope)
            return self._indexed_cell(indexed, index)
        return self._eval_expression(expression, scope)

    def _indexed_cell(
        self, target: LiteralExpression, index: int, require_mutable: bool = False
    ) -> LiteralExpression:
        if type(target.value) is ComptimeArrayValue:
            self._check_array_index(target.value, index)
            return target.value.elements[index]
        if type(target.value) is ComptimeBorrowValue:
            if require_mutable and not target.value.mutable:
                raise CompileTimeError('Cannot assign through a read-only comptime borrow.')
            return target.value.element_cell(index)
        raise CompileTimeError(f'Cannot index comptime value of type "{target.type}".')

    def _slice_borrow_from_expression(
        self, expression: SliceExpression, scope: CompileTimeScope, mode: str
    ) -> LiteralExpression:
        mutable = borrow_mode_can_write(mode)
        target = self._storage_value(expression.target, scope)
        _require_assigned(target, _place_label(expression.target))
        if type(target.value) is ComptimeArrayValue:
            array = target.value
            base_start = 0
            length = len(array.elements)
        elif type(target.value) is ComptimeBorrowValue and target.value.array is not None:
            if mutable and not target.value.mutable:
                raise CompileTimeError('Cannot create a writable slice from a read-only comptime borrow.')
            array = target.value.array
            base_start = target.value.start
            length = target.value.window_length()
        else:
            raise CompileTimeError(f'Cannot slice comptime value of type "{target.type}".')

        start = 0 if expression.start is None else self._index_value(expression.start, scope)
        end = length if expression.end is None else self._index_value(expression.end, scope)
        if start < 0 or end < start or end > length:
            raise CompileTimeError(f'Invalid comptime slice range {start}..{end} for length {length}.')

        type_ref = self.compile_time_pass._slice_type(
            array.element_type, mode
        )
        return LiteralExpression(
            ComptimeBorrowValue(
                copy.deepcopy(type_ref),
                mutable,
                array=array,
                start=base_start + start,
                length=end - start,
            ),
            self.compile_time_pass._type_name(type_ref),
        )

    def _index_borrow_from_expression(
        self, expression: IndexExpression, scope: CompileTimeScope, mode: str
    ) -> LiteralExpression:
        mutable = borrow_mode_can_write(mode)
        target = self._storage_value(expression.target, scope)
        index = self._index_value(expression.index, scope)
        if type(target.value) is ComptimeArrayValue:
            self._check_array_index(target.value, index)
            type_ref = self.compile_time_pass._element_borrow_type(target.value.element_type, mode)
            return LiteralExpression(
                ComptimeBorrowValue(
                    copy.deepcopy(type_ref),
                    mutable,
                    array=target.value,
                    start=index,
                    length=None,
                ),
                self.compile_time_pass._type_name(type_ref),
            )
        if type(target.value) is ComptimeBorrowValue:
            if mutable and not target.value.mutable:
                raise CompileTimeError('Cannot create a writable borrow from a read-only comptime borrow.')
            cell = target.value.element_cell(index)
            if target.value.array is not None:
                type_ref = self.compile_time_pass._element_borrow_type(
                    target.value.array.element_type, mode
                )
                return LiteralExpression(
                    ComptimeBorrowValue(
                        copy.deepcopy(type_ref),
                        mutable,
                        array=target.value.array,
                        start=target.value.start + index,
                        length=None,
                    ),
                    self.compile_time_pass._type_name(type_ref),
                )
            type_ref = self.compile_time_pass._literal_type_reference(cell)
            type_ref.borrow = mode
            return LiteralExpression(
                ComptimeBorrowValue(copy.deepcopy(type_ref), mutable, cell=cell),
                self.compile_time_pass._type_name(type_ref),
            )
        raise CompileTimeError(f'Cannot index comptime value of type "{target.type}".')

    def _index_value(self, expression: Expression, scope: CompileTimeScope) -> int:
        value = self._eval_expression(expression, scope)
        if type(value.value) is bool or type(value.value) is not int:
            raise CompileTimeError(f'Comptime index must be an integer, got "{value.type}".')
        return value.value

    def _check_array_index(self, array: ComptimeArrayValue, index: int) -> None:
        if index < 0 or index >= len(array.elements):
            raise CompileTimeError(
                f'Comptime array index {index} is out of bounds for length {len(array.elements)}.'
            )

    def _eval_composite_operator(
        self, operator: str, left: LiteralExpression, right: LiteralExpression
    ) -> LiteralExpression:
        if (
            isinstance(left.value, ComptimeBorrowValue)
            and left.value.array is None
            and left.value.cell is not None
        ):
            left = _clone_comptime_literal(left.value.cell)
        if (
            isinstance(right.value, ComptimeBorrowValue)
            and right.value.array is None
            and right.value.cell is not None
        ):
            right = _clone_comptime_literal(right.value.cell)
        if operator in {'&&', '||'}:
            if left.type != 'bool' or right.type != 'bool':
                raise CompileTimeError(
                    f'Logical operator "{operator}" requires bool operands.'
                )
            return LiteralExpression(
                (bool(left.value) and bool(right.value))
                if operator == '&&'
                else (bool(left.value) or bool(right.value)),
                'bool',
            )
        if operator in {'&', '|', '^', '<<', '>>'}:
            if not is_bitwise_type(left.type):
                raise CompileTimeError(
                    f'Bitwise operator "{operator}" requires integer operands.'
                )
            if operator in {'&', '|', '^'} and left.type != right.type:
                raise CompileTimeError(
                    f'Bitwise operator "{operator}" requires matching operand types.'
                )
            try:
                result = bitwise_value(
                    operator, int(left.value), left.type, int(right.value)
                )
            except (TypeError, ValueError) as err:
                raise CompileTimeError(str(err)) from err
            return LiteralExpression(result, left.type)
        if operator in {'+', '-', '*', '/', '%'}:
            merged_type = self.compile_time_pass._merge_types(left, right)
            if not is_numeric_type(merged_type) or is_raw_byte_type(merged_type):
                raise CompileTimeError(
                    f'Operator "{operator}" is not implemented for comptime values of type "{merged_type}".'
                )
            try:
                operations = {
                    '+': lambda: left.value + right.value,
                    '-': lambda: left.value - right.value,
                    '*': lambda: left.value * right.value,
                    '/': lambda: left.value / right.value if merged_type in {'f32', 'f64'} else divide_integers('/', left.value, right.value, merged_type),
                    '%': lambda: math.fmod(left.value, right.value) if merged_type in {'f32', 'f64'} else divide_integers('%', left.value, right.value, merged_type),
                }
                result = operations[operator]()
                return LiteralExpression(
                    cast_builtin_value(result, merged_type, truncate=True), merged_type
                )
            except (TypeError, ValueError, ArithmeticError) as err:
                raise CompileTimeError(
                    f'Cannot evaluate {merged_type} operator "{operator}".'
                ) from err
        if operator in {'==', '!=', '<', '>', '<=', '>='}:
            return LiteralExpression(
                self.compile_time_pass._compare_comptime_values(left, right, operator),
                'bool',
            )
        self._unknown_operator(operator)

    def _eval_unary_operator(
        self, operator: str, value: LiteralExpression
    ) -> LiteralExpression:
        if operator == '-':
            if not is_negatable_type(value.type):
                raise CompileTimeError(
                    'Unary operator "-" requires a signed integer or floating-point operand.'
                )
            try:
                return LiteralExpression(
                    cast_builtin_value(-value.value, value.type, truncate=True), value.type
                )
            except (TypeError, ValueError, OverflowError) as err:
                raise CompileTimeError(
                    f'Cannot evaluate {value.type} operator "-".'
                ) from err
        if operator != '~' or not is_bitwise_type(value.type):
            raise CompileTimeError(
                f'Unary operator "{operator}" requires an integer operand.'
            )
        return LiteralExpression(
            bitwise_value(operator, int(value.value), value.type), value.type
        )

    def _is_truthy(self, value: LiteralExpression) -> bool:
        if (
            isinstance(value.value, ComptimeBorrowValue)
            and value.value.array is None
            and value.value.cell is not None
        ):
            value = value.value.cell
        if is_bool_type(value.type):
            return bool(value.value)
        raise CompileTimeError(
            f'Cannot use comptime value of type "{value.type}" as a condition.'
        )

    def _void_return_value(self) -> LiteralExpression:
        return LiteralExpression(None, 'void')

    def _return_outside_function(self) -> None:
        raise CompileTimeError('Return statement outside of comptime function execution.')

    def _unexpected_comptime_statement(self, statement: Statement) -> None:
        raise CompileTimeError(
            f'Unexpected comptime statement "{type(statement).__name__}" during comptime execution.'
        )

    def _unknown_statement(self, statement: Statement) -> None:
        raise CompileTimeFeatureNotImplemented(
            f'Comptime execution of {type(statement).__name__} statements is not implemented yet.'
        )

    def _unknown_expression(self, expression: Expression) -> None:
        raise CompileTimeError(
            f'Unknown comptime expression type "{type(expression).__name__}".'
        )

    def _unknown_operator(self, operator: str) -> None:
        raise CompileTimeError(f'Unknown comptime operator "{operator}".')

    def _loop_iteration_limit_exceeded(self, loop_name: str) -> None:
        raise CompileTimeError(
            f'Comptime {loop_name} loop exceeded {self.LOOP_ITERATION_LIMIT} iterations.'
        )
