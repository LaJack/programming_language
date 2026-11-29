from __future__ import annotations

import copy
import struct

import sys
from dataclasses import dataclass, fields, is_dataclass

from .borrow_modes import borrow_mode_can_write
from .builtin_types import BUILTIN_TYPE_SPECS, wrap_integer
from .hir_nodes import (
    HIRAssignment,
    HIRBlock,
    HIRSequence,
    HIRBorrowExpression,
    HIRCallExpression,
    HIRCatchArm,
    HIRCatchExpression,
    HIRCompositeExpression,
    HIRUnaryExpression,
    HIRDereferenceExpression,
    HIRDeclaration,
    HIREnumConstructExpression,
    HIREnumDeclaration,
    HIRExpression,
    HIRExpressionStatement,
    HIRFieldAccessExpression,
    HIRFor,
    HIRFormattedStringExpression,
    HIRFunctionDeclaration,
    HIRGlobalVariable,
    HIRIf,
    HIRIndexExpression,
    HIRInitializedSliceExpression,
    HIRLiteralExpression,
    HIRMatch,
    HIRMaybeUninitBorrowExpression,
    HIRMaybeUninitTakeExpression,
    HIRMaybeUninitWriteExpression,
    HIRNode,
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
    HIRUnsafeBlock,
    HIRTypeDeclaration,
    HIRVariableDeclaration,
    HIRVariableExpression,
    HIRViewDeclaration,
    HIRWhile,
)
from .llvm_ir import (
    LLVMDebugMember,
    LLVMDebugType,
    LLVMDebugVariable,
    LLVMFunction,
    LLVMInstruction,
    LLVMModule,
    quoted,
)
from .source_model import (
    FrozenArrayValue,
    FrozenStructValue,
    FrozenUnionValue,
    SourceSpan,
    TypeReference,
)


SIGNED_FAMILIES = {'signed', 'endian_signed'}
INTEGER_FAMILIES = {'signed', 'unsigned', 'endian_signed', 'raw'}

class LLVMLoweringError(Exception):
    def __init__(self, message: str, span=None) -> None:
        super().__init__(message)
        self.span = span


@dataclass(frozen=True)
class LLVMValue:
    type_name: str
    operand: str
    type_ref: TypeReference


@dataclass(frozen=True)
class InlineCandidate:
    declaration: HIRFunctionDeclaration
    name: str
    cost: int


@dataclass(frozen=True)
class InlineFrame:
    declaration: HIRFunctionDeclaration
    name: str
    continuation: str
    return_slot: str | None


# Marks a fatal error's tag (D22): no handler's tag matches it, and catch-alls
# in the source let it pass.
FATAL_TAG = 1 << 30


@dataclass(frozen=True)
class ErrorPayload:
    """The payload of an error in flight: an SSA value of `type_name`, which is
    either one error's own type or a payload union sized for a set of errors."""
    operand: str
    type_name: str
    size: int
    align: int


class FunctionBuilder:
    def __init__(
        self,
        lowerer: 'LLVMLoweringPass',
        declaration: HIRFunctionDeclaration | None,
        function_name: str = 'main',
    ):
        self.lowerer = lowerer
        self.declaration = declaration
        self.blocks: list[tuple[str, list[LLVMInstruction]]] = [('entry', [])]
        self.block = self.blocks[0][1]
        self.terminated = False
        self.counter = 0
        self.label_counter = 0
        self.entry_alloca_count = 0
        self.env: dict[str, tuple[str, TypeReference]] = dict(lowerer.global_env)
        self.error_handlers: list[str] = []
        self.caught_errors: list[tuple[str, ErrorPayload]] = []
        self.has_error_slots = False
        self.current_span = declaration.span if declaration is not None else None
        self.current_scope = 0
        self.debug_scopes: list[tuple[int, int, SourceSpan]] = []
        self.scope_counter = 0
        self.function_name = function_name
        self.inline_frames: list[InlineFrame] = []
        self.inline_cost = 0

    def temp(self, prefix: str = 'v') -> str:
        self.counter += 1
        return f'%{prefix}{self.counter}'

    def label(self, prefix: str) -> str:
        self.label_counter += 1
        return f'{prefix}.{self.label_counter}'

    def emit(self, instruction: str) -> None:
        if self.terminated:
            return
        self.block.append(LLVMInstruction(
            instruction, self.current_span, self.current_scope
        ))

    def declare_debug_variable(
        self,
        name: str,
        type_ref: TypeReference,
        slot: str,
        span,
        argument: int = 0,
    ) -> None:
        if not self.lowerer.module.debug or span is None or span.source_path is None:
            return
        type_key = self.lowerer._debug_type(type_ref)
        self.block.append(LLVMInstruction(
            '', span, self.current_scope,
            LLVMDebugVariable(name, type_key, slot, span, argument),
        ))

    def push_scope(self, span) -> int:
        previous = self.current_scope
        if self.lowerer.module.debug and span is not None and span.source_path is not None:
            self.scope_counter += 1
            self.current_scope = self.scope_counter
            self.debug_scopes.append((self.current_scope, previous, span))
        return previous

    def pop_scope(self, previous: int) -> None:
        self.current_scope = previous

    def terminate(self, instruction: str) -> None:
        self.emit(instruction)
        self.terminated = True

    def start(self, label: str) -> None:
        self.blocks.append((label, []))
        self.block = self.blocks[-1][1]
        self.terminated = False

    def branch(self, label: str) -> None:
        if not self.terminated:
            self.terminate(f'br label %{label}')

    def alloca(self, type_name: str, prefix: str = 'slot') -> str:
        value = self.temp(prefix)
        self.named_alloca(value, type_name)
        return value

    def named_alloca(self, value: str, type_name: str) -> None:
        entry = self.blocks[0][1]
        entry.insert(
            self.entry_alloca_count,
            LLVMInstruction(f'{value} = alloca {type_name}'),
        )
        self.entry_alloca_count += 1


class LLVMLoweringPass:
    INLINE_DEPTH_LIMIT = 4
    INLINE_COST_LIMIT = 400

    def __init__(
        self,
        *,
        debug: bool = False,
        optimization: int = 0,
        effect_inlining: bool = True,
    ) -> None:
        self.module = LLVMModule(debug=debug, optimization=optimization)
        self.effect_inlining = effect_inlining
        self.types: dict[str, HIRTypeDeclaration | HIREnumDeclaration] = {}
        self.views: dict[str, HIRViewDeclaration] = {}
        self.functions: dict[str, HIRFunctionDeclaration] = {}
        self.inline_candidates: dict[str, InlineCandidate] = {}
        self.global_env: dict[str, tuple[str, TypeReference]] = {}
        self.string_globals: dict[bytes, str] = {}
        self.error_tags: dict[str, int] = {}
        self.payload_types: set[str] = set()
        self.result_types: dict[tuple[str, str], str] = {}
        self.builder: FunctionBuilder | None = None

    def lower(self, program: HIRProgram) -> LLVMModule:
        self.fatal_crossings = program.fatal_crossings
        self.program_body_fatal = program.body_fatal
        self.fatal_runtime = False
        self.types = {
            declaration.name: declaration
            for declaration in program.declarations
            if isinstance(declaration, (HIRTypeDeclaration, HIREnumDeclaration))
            and not getattr(declaration, 'extern', False)
        }
        self.views = {
            declaration.name: declaration
            for declaration in program.declarations
            if isinstance(declaration, HIRViewDeclaration)
        }
        self.functions = {
            declaration.name: declaration
            for declaration in program.declarations
            if isinstance(declaration, HIRFunctionDeclaration)
        }
        self._collect_inline_candidates(program)
        self._collect_error_tags(program)
        self._declare_runtime()
        if self.module.debug:
            self.module.declarations.append(
                'declare void @llvm.dbg.declare(metadata, metadata, metadata)'
            )
        self._declare_types()
        self._declare_error_payload()
        self._declare_globals(program)
        self._declare_functions(program)
        for declaration in program.declarations:
            if isinstance(declaration, HIRFunctionDeclaration) and not declaration.extern:
                self.module.functions.append(self._function(declaration))
            elif isinstance(declaration, (HIRTypeDeclaration, HIREnumDeclaration)):
                for method in declaration.methods:
                    self.module.functions.append(
                        self._function(
                            method,
                            declaration.name,
                            declaration.source_name or declaration.name,
                        )
                    )
        self.module.functions.append(self._main(program))
        return self.module

    def _declare_runtime(self) -> None:
        self.module.type_definitions.append('%jack.str = type { ptr, i64 }')
        self.module.declarations.extend([
            'declare i32 @printf(ptr, ...)',
            'declare void @abort() noreturn',
            'declare i32 @memcmp(ptr, ptr, i64)',
            'declare i16 @llvm.bswap.i16(i16)',
            'declare i32 @llvm.bswap.i32(i32)',
            'declare i64 @llvm.bswap.i64(i64)',
            'declare i32 @jack_process_init_args(i32, ptr)',
            'declare { ptr, i64 } @jack_process_arguments()',
            'declare void @jack_process_dispose_args()',
        ])

    def _declare_types(self) -> None:
        for declaration in self.types.values():
            if getattr(declaration, 'language_item', None) == 'MaybeUninit':
                continue
            if isinstance(declaration, HIREnumDeclaration):
                for variant in declaration.variants:
                    payload = ', '.join(self._type(field.type_ref) for field in variant.fields) or 'i8'
                    self.module.type_definitions.append(
                        f'{self._enum_variant_type(declaration.name, variant.name)} = type {{ {payload} }}'
                    )
                payload_size, payload_align = self._enum_payload_layout(declaration)
                scalar = {1: 'i8', 2: 'i16', 4: 'i32', 8: 'i64'}[payload_align]
                scalar_size = payload_align
                fields = (
                    f'i32, {{ {scalar}, '
                    f'[{max(payload_size - scalar_size, 0)} x i8] }}'
                )
            else:
                fields = ', '.join(self._type(field.type_ref) for field in declaration.fields)
            if not fields:
                fields = 'i8'
            self.module.type_definitions.append(
                f'{self._named_type(declaration.name)} = type {{ {fields} }}'
            )
        for declaration in self.views.values():
            fields = ', '.join(self._view_field_type(field.type_ref) for field in declaration.fields)
            if not fields:
                fields = 'i8'
            self.module.type_definitions.append(
                f'{self._named_type(declaration.name)} = type {{ {fields} }}'
            )

    def _enum_variant_type(self, enum_name: str, variant_name: str) -> str:
        return self._named_type(f'{enum_name}$variant${variant_name}')

    def _enum_payload_layout(self, declaration: HIREnumDeclaration) -> tuple[int, int]:
        largest = 1
        maximum_alignment = 1
        for variant in declaration.variants:
            offset = 0
            alignment = 1
            for field in variant.fields:
                size, field_alignment = self._abi_size_align(field.type_ref)
                offset = self._align_to(offset, field_alignment)
                offset += size
                alignment = max(alignment, field_alignment)
            largest = max(largest, self._align_to(offset, alignment))
            maximum_alignment = max(maximum_alignment, alignment)
        return self._align_to(largest, maximum_alignment), maximum_alignment

    def _abi_size_align(self, type_ref: TypeReference) -> tuple[int, int]:
        if type_ref.borrow is not None or type_ref.pointer_mode is not None:
            return 8, 8
        if type_ref.is_slice or type_ref.name == 'str':
            return 16, 8
        if type_ref.array_size is not None:
            size, alignment = self._abi_size_align(self._element_type(type_ref))
            stride = self._align_to(size, alignment)
            return stride * int(type_ref.array_size), alignment
        if type_ref.name in BUILTIN_TYPE_SPECS:
            size = max(1, (BUILTIN_TYPE_SPECS[type_ref.name].bits + 7) // 8)
            return size, min(size, 8)
        declaration = self.types.get(type_ref.name)
        if isinstance(declaration, HIREnumDeclaration):
            payload_size, payload_align = self._enum_payload_layout(declaration)
            alignment = max(4, payload_align)
            offset = self._align_to(4, payload_align)
            return self._align_to(offset + payload_size, alignment), alignment
        if isinstance(declaration, HIRTypeDeclaration):
            offset = 0
            alignment = 1
            for field in declaration.fields:
                size, field_alignment = self._abi_size_align(field.type_ref)
                offset = self._align_to(offset, field_alignment)
                offset += size
                alignment = max(alignment, field_alignment)
            return max(1, self._align_to(offset, alignment)), alignment
        return 8, 8

    def _declare_error_payload(self) -> None:
        # Local error slots hold any error, so they use the union of every error
        # type; only the stack frame pays for it, not the calling convention.
        self.slot_payload = self._payload_type(self.error_tags)

    def _payload_type(self, error_names) -> ErrorPayload:
        """The payload union for a set of errors: sized and aligned for the
        largest of them, laid out like a union's payload (D22, E1)."""
        size, align = 1, 1
        for name in error_names:
            error_size, error_align = self._abi_size_align(TypeReference(name))
            size, align = max(size, error_size), max(align, error_align)
        size = self._align_to(size, align)
        type_name = f'%jack.error.payload.{size}.{align}'
        if type_name not in self.payload_types:
            scalar = {1: 'i8', 2: 'i16', 4: 'i32', 8: 'i64'}[align]
            self.module.type_definitions.append(
                f'{type_name} = type {{ {scalar}, [{size - align} x i8] }}'
            )
            self.payload_types.add(type_name)
        return ErrorPayload('zeroinitializer', type_name, size, align)

    def _error_value_payload(self, value: LLVMValue, error_name: str) -> ErrorPayload:
        size, align = self._abi_size_align(TypeReference(error_name))
        return ErrorPayload(value.operand, value.type_name, size, align)

    def _convert_payload(self, payload: ErrorPayload, target: ErrorPayload) -> ErrorPayload:
        """Reinterpret a payload as another layout through memory. The larger
        layout of the two, which is also the more aligned one, holds both."""
        if payload.type_name == target.type_name:
            return payload
        holder = target if (target.size, target.align) >= (payload.size, payload.align) else payload
        slot = self._b.alloca(holder.type_name, 'error.cast')
        self._b.emit(f'store {payload.type_name} {payload.operand}, ptr {slot}')
        converted = self._b.temp('error.cast')
        self._b.emit(f'{converted} = load {target.type_name}, ptr {slot}')
        return ErrorPayload(converted, target.type_name, target.size, target.align)

    def _declare_globals(self, program: HIRProgram) -> None:
        for declaration in program.declarations:
            if not isinstance(declaration, HIRGlobalVariable):
                continue
            symbol = declaration.symbol
            name = self._global_name(symbol.name)
            self.global_env[symbol.name] = (name, symbol.type_ref)
            type_name = self._type(symbol.type_ref)
            if symbol.extern:
                self.module.globals.append(f'{name} = external global {type_name}')
            elif symbol.constant:
                if not isinstance(declaration.initializer, HIRLiteralExpression):
                    raise LLVMLoweringError('Const globals require a folded literal initializer.')
                initializer = self._llvm_frozen_constant(
                    declaration.initializer.value, symbol.type_ref
                )
                self.module.globals.append(f'{name} = constant {type_name} {initializer}')
            else:
                self.module.globals.append(f'{name} = global {type_name} zeroinitializer')

    def _llvm_frozen_constant(self, value: object, type_ref: TypeReference) -> str:
        if isinstance(value, FrozenArrayValue):
            element_type = self._element_type(type_ref)
            llvm_type = self._type(element_type)
            return '[' + ', '.join(
                f'{llvm_type} {self._llvm_frozen_constant(element, element_type)}'
                for element in value.elements
            ) + ']'
        if isinstance(value, FrozenStructValue):
            declaration = self.types.get(type_ref.name)
            if declaration is None:
                raise LLVMLoweringError(f'Unknown const struct type "{type_ref.name}".')
            fields = dict(value.fields)
            return '{ ' + ', '.join(
                f'{self._type(field.type_ref)} '
                f'{self._llvm_frozen_constant(fields[field.name], field.type_ref)}'
                for field in declaration.fields
            ) + ' }'
        if isinstance(value, FrozenUnionValue):
            declaration = self.types.get(type_ref.name)
            if not isinstance(declaration, HIREnumDeclaration):
                raise LLVMLoweringError(f'Unknown const union type "{type_ref.name}".')
            payload_size, payload_align = self._enum_payload_layout(declaration)
            scalar = {1: 'i8', 2: 'i16', 4: 'i32', 8: 'i64'}[payload_align]
            carrier = (
                f'{{ {scalar}, [{max(payload_size - payload_align, 0)} x i8] }}'
            )
            payload = bytearray(payload_size)
            variant = declaration.variants[value.discriminant]
            offset = 0
            for field, frozen_value in zip(variant.fields, value.fields):
                size, alignment = self._abi_size_align(field.type_ref)
                offset = self._align_to(offset, alignment)
                encoded = self._frozen_bytes(
                    frozen_value, field.type_ref
                )
                payload[offset:offset + size] = encoded[:size]
                offset += size
            first = int.from_bytes(payload[:payload_align], sys.byteorder)
            remaining = payload[payload_align:]
            tail = '[' + ', '.join(f'i8 {byte}' for byte in remaining) + ']'
            payload_constant = f'{{ {scalar} {first}, [{len(remaining)} x i8] {tail} }}'
            return f'{{ i32 {value.discriminant}, {carrier} {payload_constant} }}'
        if type_ref.name == 'bool':
            return 'true' if value else 'false'
        if type_ref.name in {'f32', 'f64'}:
            return str(float(value))
        return str(int(value))

    def _frozen_bytes(self, value: object, type_ref: TypeReference) -> bytes:
        size, _ = self._abi_size_align(type_ref)
        if isinstance(value, FrozenArrayValue):
            element_type = self._element_type(type_ref)
            element_size, element_align = self._abi_size_align(element_type)
            stride = self._align_to(element_size, element_align)
            result = bytearray(size)
            for index, element in enumerate(value.elements):
                encoded = self._frozen_bytes(element, element_type)
                start = index * stride
                result[start:start + element_size] = encoded[:element_size]
            return bytes(result)
        if isinstance(value, FrozenStructValue):
            declaration = self.types[type_ref.name]
            frozen_fields = dict(value.fields)
            result = bytearray(size)
            offset = 0
            for field in declaration.fields:
                field_size, field_align = self._abi_size_align(field.type_ref)
                offset = self._align_to(offset, field_align)
                encoded = self._frozen_bytes(frozen_fields[field.name], field.type_ref)
                result[offset:offset + field_size] = encoded[:field_size]
                offset += field_size
            return bytes(result)
        if isinstance(value, FrozenUnionValue):
            declaration = self.types[type_ref.name]
            assert isinstance(declaration, HIREnumDeclaration)
            payload_size, payload_align = self._enum_payload_layout(declaration)
            result = bytearray(size)
            result[:4] = int(value.discriminant).to_bytes(4, sys.byteorder)
            payload_offset = self._align_to(4, payload_align)
            variant = declaration.variants[value.discriminant]
            offset = 0
            for field, frozen_value in zip(variant.fields, value.fields):
                field_size, field_align = self._abi_size_align(field.type_ref)
                offset = self._align_to(offset, field_align)
                encoded = self._frozen_bytes(frozen_value, field.type_ref)
                result[payload_offset + offset:payload_offset + offset + field_size] = encoded[:field_size]
                offset += field_size
            return bytes(result)
        if type_ref.name == 'bool':
            return bytes((1 if value else 0,))
        if type_ref.name in {'f32', 'f64'}:
            return struct.pack('=f' if type_ref.name == 'f32' else '=d', float(value))
        spec = BUILTIN_TYPE_SPECS[type_ref.name]
        signed = spec.family in {'signed', 'endian_signed'}
        return int(value).to_bytes(size, sys.byteorder, signed=signed)

    def _declare_functions(self, program: HIRProgram) -> None:
        declarations: list[tuple[HIRFunctionDeclaration, str | None]] = []
        for declaration in program.declarations:
            if isinstance(declaration, HIRFunctionDeclaration):
                declarations.append((declaration, None))
            elif isinstance(declaration, (HIRTypeDeclaration, HIREnumDeclaration)):
                declarations.extend((method, declaration.name) for method in declaration.methods)
        for function, owner in declarations:
            name = self._function_name(function, owner)
            return_type = self._function_return_type(function, name)
            parameters = self._function_parameter_types(function, owner)
            if function.extern:
                params = ', '.join(parameters)
                self.module.declarations.append(
                    f'declare {return_type} @{quoted(name)}({params})'
                )

    def _function(
        self,
        declaration: HIRFunctionDeclaration,
        owner: str | None = None,
        debug_owner: str | None = None,
    ) -> LLVMFunction:
        function_name = self._function_name(declaration, owner)
        builder = FunctionBuilder(self, declaration, function_name)
        self.builder = builder
        parameters: list[tuple[str, str]] = []
        symbols = []
        if declaration.self_parameter is not None:
            symbols.append(declaration.self_parameter)
        symbols.extend(declaration.parameters)
        for index, symbol in enumerate(symbols):
            type_name = self._parameter_type(symbol.type_ref)
            parameter_name = f'p{index}'
            parameters.append((type_name, parameter_name))
            slot = builder.alloca(type_name, 'arg')
            builder.emit(f'store {type_name} %{parameter_name}, ptr {slot}')
            builder.env[symbol.name] = (slot, symbol.type_ref)
            if not symbol.synthetic:
                builder.declare_debug_variable(
                    symbol.source_name or symbol.name,
                    symbol.type_ref,
                    slot,
                    symbol.span or declaration.span,
                    index + 1,
                )
        self._statements(declaration.body, builder.env)
        if not builder.terminated:
            self._return_success(None)
        function = LLVMFunction(
            function_name,
            self._function_return_type(declaration, function_name),
            tuple(parameters),
            tuple((label, tuple(lines)) for label, lines in builder.blocks),
            span=declaration.span,
            debug_name=(
                f'{debug_owner or owner}.{declaration.source_name or declaration.name}'
                if owner is not None
                else declaration.source_name or declaration.name
            ),
            debug_scopes=tuple(builder.debug_scopes),
            always_inline=(
                self.module.optimization > 0
                and self._is_monomorphized(declaration, owner)
            ),
        )
        self.builder = None
        return function

    def _main(self, program: HIRProgram) -> LLVMFunction:
        builder = FunctionBuilder(self, None)
        main_span = next(
            (
                statement.span
                for statement in program.top_level
                if statement.span is not None
                and statement.span.source_path is not None
            ),
            None,
        )
        builder.current_span = main_span
        self.builder = builder
        typed = program.entry_function_name is not None
        if typed:
            argument_status = builder.temp('arg.status')
            builder.emit(f'{argument_status} = call i32 @jack_process_init_args(i32 %argc, ptr %argv)')
            arguments_valid = builder.temp('args.valid')
            builder.emit(f'{arguments_valid} = icmp eq i32 {argument_status}, 0')
            start_label = builder.label('args.ready')
            invalid_label = builder.label('args.invalid')
            builder.terminate(f'br i1 {arguments_valid}, label %{start_label}, label %{invalid_label}')
            builder.start(invalid_label)
            builder.terminate(f'ret i32 {argument_status}')
            builder.start(start_label)
        for statement in program.top_level:
            previous_span = builder.current_span
            builder.current_span = statement.span or previous_span
            if isinstance(statement, HIRGlobalVariable):
                if statement.initializer is not None and not statement.symbol.constant:
                    value = (
                        self._borrow_argument(statement.initializer, builder.env)
                        if statement.symbol.type_ref.borrow is not None
                        else self._expression(statement.initializer, builder.env)
                    )
                    value = self._coerce(value, statement.symbol.type_ref)
                    pointer, _ = builder.env[statement.symbol.name]
                    builder.emit(f'store {value.type_name} {value.operand}, ptr {pointer}')
                if statement.constructor_call is not None:
                    self._expression(statement.constructor_call, builder.env)
            elif not isinstance(statement, HIRDeclaration):
                self._statement(statement, builder.env)
            builder.current_span = previous_span
        entry_status = None
        if typed and not builder.terminated:
            arguments = builder.temp('arguments')
            builder.emit(f'{arguments} = call {{ ptr, i64 }} @jack_process_arguments()')
            entry_status = builder.temp('entry.status')
            if program.entry_function_name in self.fatal_crossings:
                # A fatal error can leave main: report it and abort (D22).
                result_type = self._function_return_type(self.functions[program.entry_function_name])
                result = builder.temp('entry.result')
                builder.emit(
                    f'{result} = call {result_type} @{quoted(program.entry_function_name)}({{ ptr, i64 }} {arguments})'
                )
                ok = builder.temp('entry.ok')
                builder.emit(f'{ok} = extractvalue {result_type} {result}, 0')
                success = builder.label('entry.success')
                failure = builder.label('entry.fatal')
                builder.terminate(f'br i1 {ok}, label %{success}, label %{failure}')
                builder.start(failure)
                tag = builder.temp('entry.tag')
                builder.emit(f'{tag} = extractvalue {result_type} {result}, 1')
                self._report_fatal(tag)
                builder.start(success)
                builder.emit(f'{entry_status} = extractvalue {result_type} {result}, 3')
            else:
                builder.emit(
                    f'{entry_status} = call i32 @{quoted(program.entry_function_name)}({{ ptr, i64 }} {arguments})'
                )
        if not builder.terminated:
            if typed:
                builder.emit('call void @jack_process_dispose_args()')
                builder.terminate(f'ret i32 {entry_status}')
            else:
                builder.terminate('ret i32 0')
        function = LLVMFunction(
            'main', 'i32', (('i32', 'argc'), ('ptr', 'argv')) if typed else (),
            tuple((label, tuple(lines)) for label, lines in builder.blocks),
            span=main_span,
            debug_name='main',
            debug_scopes=tuple(builder.debug_scopes),
        )
        self.builder = None
        return function

    def _statements(self, statements: list[HIRStatement], env: dict[str, tuple[str, TypeReference]]) -> None:
        for statement in statements:
            if self._b.terminated:
                break
            self._statement(statement, env)

    def _scoped_statements(self, statements, env, span) -> None:
        previous = self._b.push_scope(span)
        try:
            self._statements(statements, env)
        finally:
            self._b.pop_scope(previous)

    def _statement(self, statement: HIRStatement, env: dict[str, tuple[str, TypeReference]]) -> None:
        previous_span = self._b.current_span
        self._b.current_span = statement.span or previous_span
        try:
            self._statement_body(statement, env)
        finally:
            self._b.current_span = previous_span

    def _statement_body(
        self, statement: HIRStatement, env: dict[str, tuple[str, TypeReference]]
    ) -> None:
        if isinstance(statement, HIRVariableDeclaration):
            type_name = self._type(statement.symbol.type_ref)
            slot = self._b.alloca(type_name, 'local')
            env[statement.symbol.name] = (slot, statement.symbol.type_ref)
            type_declaration = self.types.get(statement.symbol.type_ref.name)
            if statement.initialized and not (
                type_declaration is not None
                and getattr(type_declaration, 'language_item', None) == 'MaybeUninit'
            ):
                self._b.emit(f'store {type_name} zeroinitializer, ptr {slot}')
            if not statement.symbol.synthetic:
                self._b.declare_debug_variable(
                    statement.symbol.source_name or statement.symbol.name,
                    statement.symbol.type_ref,
                    slot,
                    statement.symbol.span or statement.span,
                )
            if isinstance(statement.initializer, (HIRArrayLiteralExpression, HIRArrayRepeatExpression)):
                # The new slot cannot alias the elements; large arrays are never
                # loaded as one aggregate.
                self._initialize_array(statement.initializer, slot, env)
            elif statement.initializer is not None:
                value = (
                    self._borrow_argument(statement.initializer, env)
                    if statement.symbol.type_ref.borrow is not None
                    else self._expression(statement.initializer, env)
                )
                value = self._coerce(value, statement.symbol.type_ref)
                self._b.emit(f'store {type_name} {value.operand}, ptr {slot}')
            if statement.constructor_call is not None:
                self._expression(statement.constructor_call, env)
            return
        if isinstance(statement, HIRAssignment):
            pointer, _ = self._lvalue(statement.target, env)
            value = (
                self._borrow_argument(statement.expr, env)
                if statement.target_type.borrow is not None
                else self._expression(statement.expr, env)
            )
            value = self._coerce(value, statement.target_type)
            self._b.emit(f'store {self._type(statement.target_type)} {value.operand}, ptr {pointer}')
            return
        if isinstance(statement, HIRExpressionStatement):
            self._expression(statement.expr, env)
            return
        if isinstance(statement, HIRPrint):
            self._print(statement, env)
            return
        if isinstance(statement, HIRReturn):
            value = None
            if statement.expr is not None:
                declaration = self._current_declaration()
                if declaration is not None and declaration.return_type.borrow is not None:
                    value = self._borrow_argument(statement.expr, env)
                else:
                    value = self._expression(statement.expr, env)
                    if declaration is None:
                        raise LLVMLoweringError(
                            'Value return reached LLVM lowering outside a function.',
                            statement.span,
                        )
                    value = self._coerce(value, declaration.return_type)
            self._return_success(value)
            return
        if isinstance(statement, HIRRaise):
            value = self._expression(statement.expr, env)
            value = self._coerce(value, statement.error_type)
            payload = self._error_value_payload(value, statement.error_type.name)
            tag = str(self.error_tags[statement.error_type.name])
            if statement.fatal_site is not None:
                tag = self._mark_fatal(tag, statement.fatal_site)
            self._propagate_error(tag, payload)
            return
        if isinstance(statement, HIRRethrow):
            if not self._b.caught_errors:
                raise LLVMLoweringError(
                    'rethrow reached LLVM lowering outside a catch.', statement.span
                )
            tag, payload = self._b.caught_errors[-1]
            self._propagate_error(
                tag, payload, fatal_errors=statement.fatal_errors, fatal_site=statement.fatal_site,
            )
            return
        if isinstance(statement, HIRBlock):
            self._scoped_statements(statement.body, dict(env), statement.span)
            return
        if isinstance(statement, HIRSequence):
            self._statements(statement.body, env)
            return
        if isinstance(statement, HIRIf):
            self._if(statement, env)
            return
        if isinstance(statement, HIRMatch):
            self._match(statement, env, None)
            return
        if isinstance(statement, HIRWhile):
            self._while(statement, env)
            return
        if isinstance(statement, HIRFor):
            self._for(statement, env)
            return
        if isinstance(statement, HIRTry):
            self._try(statement, env)
            return
        if isinstance(statement, HIRErrorCleanup):
            self._error_cleanup(statement, env)
            return
        if isinstance(statement, HIRUnsafeBlock):
            self._scoped_statements(statement.body, dict(env), statement.span)
            return
        raise LLVMLoweringError(
            f'Unsupported HIR statement {type(statement).__name__}.', statement.span
        )

    def _if(self, statement: HIRIf, env) -> None:
        merge = self._b.label('if.end')
        next_test = None
        for index, branch in enumerate(statement.branches):
            if next_test is not None:
                self._b.start(next_test)
            body_label = self._b.label('if.body')
            next_test = self._b.label('if.next')
            condition = self._expression(branch.condition, env)
            self._b.terminate(f'br i1 {condition.operand}, label %{body_label}, label %{next_test}')
            self._b.start(body_label)
            self._scoped_statements(branch.body, dict(env), branch.span or statement.span)
            self._b.branch(merge)
        assert next_test is not None
        self._b.start(next_test)
        if statement.else_body is not None:
            self._scoped_statements(statement.else_body, dict(env), statement.span)
        self._b.branch(merge)
        self._b.start(merge)

    def _match(self, statement: HIRMatch, env, result_slot: str | None) -> None:
        scrutinee = self._expression(statement.scrutinee, env)
        enum_type = self._type(self._element_type(statement.scrutinee.type_ref))
        value_slot = self._b.alloca(enum_type, 'match.value')
        if statement.ownership in {'in', 'out', 'inout'}:
            source_ptr = scrutinee.operand
        else:
            self._b.emit(f'store {enum_type} {scrutinee.operand}, ptr {value_slot}')
            source_ptr = value_slot
        tag_ptr = self._b.temp('match.tag.ptr')
        self._b.emit(
            f'{tag_ptr} = getelementptr inbounds {enum_type}, ptr {source_ptr}, i32 0, i32 0'
        )
        tag = self._b.temp('match.tag')
        self._b.emit(f'{tag} = load i32, ptr {tag_ptr}')
        merge = self._b.label('match.end')
        labels = [self._b.label('match.arm') for _ in statement.arms]
        wildcard = next(
            (labels[index] for index, arm in enumerate(statement.arms) if arm.discriminant is None),
            merge,
        )
        cases = ' '.join(
            f'i32 {arm.discriminant}, label %{labels[index]}'
            for index, arm in enumerate(statement.arms)
            if arm.discriminant is not None
        )
        self._b.terminate(f'switch i32 {tag}, label %{wildcard} [ {cases} ]')
        declaration = self.types[self._element_type(statement.scrutinee.type_ref).name]
        assert isinstance(declaration, HIREnumDeclaration)
        payload_ptr = self._b.temp('match.payload.ptr')
        for arm_index, arm in enumerate(statement.arms):
            self._b.start(labels[arm_index])
            arm_env = dict(env)
            if arm.discriminant is not None:
                variant = declaration.variants[arm.discriminant]
                self._b.emit(
                    f'{payload_ptr}.{arm_index} = getelementptr inbounds {enum_type}, ptr {source_ptr}, i32 0, i32 1'
                )
                for binding in arm.bindings:
                    if binding.symbol is None:
                        continue
                    field = variant.fields[binding.field_index]
                    field_ptr = self._b.temp('match.field.ptr')
                    variant_type = self._enum_variant_type(declaration.name, variant.name)
                    self._b.emit(
                        f'{field_ptr} = getelementptr inbounds {variant_type}, '
                        f'ptr {payload_ptr}.{arm_index}, i32 0, i32 {binding.field_index}'
                    )
                    slot = self._b.alloca(self._type(binding.symbol.type_ref), 'match.binding')
                    if statement.ownership in {'in', 'out', 'inout'}:
                        self._b.emit(f'store ptr {field_ptr}, ptr {slot}')
                    else:
                        loaded = self._b.temp('match.field')
                        field_type = self._type(field.type_ref)
                        self._b.emit(f'{loaded} = load {field_type}, ptr {field_ptr}')
                        self._b.emit(f'store {field_type} {loaded}, ptr {slot}')
                    arm_env[binding.symbol.name] = (slot, binding.symbol.type_ref)
            if arm.expression is not None and result_slot is not None:
                result = self._coerce(
                    self._expression(arm.expression, arm_env), statement.type_ref
                )
                self._b.emit(
                    f'store {self._type(statement.type_ref)} {result.operand}, ptr {result_slot}'
                )
            if arm.body is not None:
                self._scoped_statements(arm.body, arm_env, arm.span or statement.span)
            self._b.branch(merge)
        self._b.start(merge)

    def _while(self, statement: HIRWhile, env) -> None:
        condition_label = self._b.label('while.cond')
        body_label = self._b.label('while.body')
        end_label = self._b.label('while.end')
        self._b.branch(condition_label)
        self._b.start(condition_label)
        condition_env = dict(env)
        self._statements(statement.condition_setup, condition_env)
        condition = self._expression(statement.condition, condition_env)
        self._b.terminate(f'br i1 {condition.operand}, label %{body_label}, label %{end_label}')
        self._b.start(body_label)
        self._scoped_statements(statement.body, dict(env), statement.span)
        self._b.branch(condition_label)
        self._b.start(end_label)

    def _for(self, statement: HIRFor, env) -> None:
        previous_scope = self._b.push_scope(statement.span)
        try:
            self._for_body(statement, env)
        finally:
            self._b.pop_scope(previous_scope)

    def _for_body(self, statement: HIRFor, env) -> None:
        loop_env = dict(env)
        if statement.condition_setup:
            raise LLVMLoweringError(
                'For condition setup must be normalized before LLVM lowering.',
                statement.span,
            )
        if statement.initializer is not None:
            self._statement(statement.initializer, loop_env)
        condition_label = self._b.label('for.cond')
        body_label = self._b.label('for.body')
        end_label = self._b.label('for.end')
        self._b.branch(condition_label)
        self._b.start(condition_label)
        if statement.condition is None:
            self._b.branch(body_label)
        else:
            condition = self._expression(statement.condition, loop_env)
            self._b.terminate(f'br i1 {condition.operand}, label %{body_label}, label %{end_label}')
        self._b.start(body_label)
        self._statements(statement.body, dict(loop_env))
        if statement.update is not None and not self._b.terminated:
            self._statement(statement.update, loop_env)
        self._b.branch(condition_label)
        self._b.start(end_label)

    def _error_cleanup(self, statement: HIRErrorCleanup, env) -> None:
        """One handler for every error the body raises: clean up, then propagate."""
        handler = self._b.label('cleanup.error')
        merge = self._b.label('cleanup.end')
        self._ensure_error_slots()
        self._b.error_handlers.append(handler)
        self._scoped_statements(statement.body, dict(env), statement.span)
        self._b.error_handlers.pop()
        self._b.branch(merge)
        self._b.start(handler)
        tag, payload = self._load_error_slot()
        self._scoped_statements(statement.cleanup, dict(env), statement.span)
        self._propagate_error(tag, payload)
        self._b.start(merge)

    def _catch_all_passes_fatal(self, tag: str, body_label: str) -> str:
        """A catch-all in the source runs for every error but a fatal one, which
        goes on to the next handler (D22)."""
        next_label = self._b.label('catch.next')
        marked = self._b.temp('fatal.bit')
        self._b.emit(f'{marked} = and i32 {tag}, {FATAL_TAG}')
        fatal = self._b.temp('fatal')
        self._b.emit(f'{fatal} = icmp ne i32 {marked}, 0')
        self._b.terminate(f'br i1 {fatal}, label %{next_label}, label %{body_label}')
        return next_label

    def _catch_expression(self, expression: HIRCatchExpression, env) -> LLVMValue:
        """The call's value, or the fallback of the arm that handles its error;
        an arm that raises or returns leaves instead (D22). The call's errors go
        to a handler of its own, which dispatches on the tag like `try`."""
        handler = self._b.label('catch.error')
        merge = self._b.label('catch.end')
        self._ensure_error_slots()
        call_env = dict(env)
        self._b.error_handlers.append(handler)
        try:
            self._statements(expression.call_prelude, call_env)
            value = self._expression(expression.call, call_env)
        finally:
            self._b.error_handlers.pop()
        slot = None
        if value.type_name != 'void':
            slot = self._b.alloca(value.type_name, 'catch.result')
            self._b.emit(f'store {value.type_name} {value.operand}, ptr {slot}')
        self._b.branch(merge)
        self._b.start(handler)
        tag, payload = self._load_error_slot()
        for arm in expression.arms:
            body_label = self._b.label('catch.arm')
            next_label = None
            if arm.error_types:
                next_label = self._b.label('catch.next')
                matches = None
                for error_type in arm.error_types:
                    test = self._b.temp('catch.match')
                    self._b.emit(f'{test} = icmp eq i32 {tag}, {self.error_tags[error_type.name]}')
                    if matches is not None:
                        either = self._b.temp('catch.match')
                        self._b.emit(f'{either} = or i1 {matches}, {test}')
                        test = either
                    matches = test
                self._b.terminate(f'br i1 {matches}, label %{body_label}, label %{next_label}')
            else:
                next_label = self._catch_all_passes_fatal(tag, body_label)
            self._b.start(body_label)
            arm_env = dict(env)
            previous_scope = self._b.push_scope(arm.span or expression.span)
            try:
                if arm.name is not None:
                    error_type = arm.error_types[0]
                    type_name = self._type(error_type)
                    caught = self._b.alloca(type_name, 'caught')
                    size, align = self._abi_size_align(error_type)
                    error_value = self._convert_payload(
                        payload, ErrorPayload('', type_name, size, align)
                    )
                    self._b.emit(f'store {type_name} {error_value.operand}, ptr {caught}')
                    self._b.declare_debug_variable(
                        arm.name, error_type, caught, arm.span or expression.span
                    )
                    arm_env[arm.name] = (caught, error_type)
                self._statements(arm.body, arm_env)
                if arm.value is not None and not self._b.terminated:
                    fallback = self._expression(arm.value, arm_env)
                    if slot is not None:
                        fallback = self._coerce(fallback, value.type_ref)
                        self._b.emit(f'store {value.type_name} {fallback.operand}, ptr {slot}')
            finally:
                self._b.pop_scope(previous_scope)
            self._b.branch(merge)
            if next_label is None:
                break
            self._b.start(next_label)
        else:
            self._propagate_error(tag, payload)
        self._b.start(merge)
        if slot is None:
            return LLVMValue('void', '', expression.type_ref)
        result = self._b.temp('catch.value')
        self._b.emit(f'{result} = load {value.type_name}, ptr {slot}')
        return LLVMValue(value.type_name, result, value.type_ref)

    def _try(self, statement: HIRTry, env) -> None:
        handler = self._b.label('try.error')
        merge = self._b.label('try.end')
        self._ensure_error_slots()
        self._b.error_handlers.append(handler)
        self._scoped_statements(statement.body, dict(env), statement.span)
        self._b.error_handlers.pop()
        self._b.branch(merge)
        self._b.start(handler)
        tag, payload = self._load_error_slot()
        for catch in statement.catches:
            body_label = self._b.label('catch.body')
            next_label = None
            if catch.error_types:
                # The handler runs when the tag is any of the errors it lists.
                next_label = self._b.label('catch.next')
                matches = None
                for error_type in catch.error_types:
                    test = self._b.temp('catch.match')
                    self._b.emit(f'{test} = icmp eq i32 {tag}, {self.error_tags[error_type.name]}')
                    if matches is not None:
                        either = self._b.temp('catch.match')
                        self._b.emit(f'{either} = or i1 {matches}, {test}')
                        test = either
                    matches = test
                self._b.terminate(f'br i1 {matches}, label %{body_label}, label %{next_label}')
            elif catch.cleanup:
                self._b.branch(body_label)
            else:
                next_label = self._catch_all_passes_fatal(tag, body_label)
            self._b.start(body_label)
            catch_env = dict(env)
            previous_scope = self._b.push_scope(catch.span or statement.span)
            try:
                if catch.name is not None:
                    error_type = catch.error_types[0]
                    type_name = self._type(error_type)
                    slot = self._b.alloca(type_name, 'caught')
                    size, align = self._abi_size_align(error_type)
                    value = self._convert_payload(
                        payload, ErrorPayload('', type_name, size, align)
                    )
                    self._b.emit(f'store {type_name} {value.operand}, ptr {slot}')
                    self._b.declare_debug_variable(
                        catch.name,
                        error_type,
                        slot,
                        catch.span or statement.span,
                    )
                    catch_env[catch.name] = (slot, error_type)
                self._b.caught_errors.append((tag, payload))
                self._statements(catch.body, catch_env)
                self._b.caught_errors.pop()
            finally:
                self._b.pop_scope(previous_scope)
            self._b.branch(merge)
            if next_label is None:
                # A catch-all is last and receives every remaining error.
                break
            self._b.start(next_label)
        else:
            self._propagate_error(tag, payload)
        self._b.start(merge)

    def _expression(self, expression: HIRExpression, env) -> LLVMValue:
        if isinstance(expression, HIRLiteralExpression):
            return self._literal(expression)
        if isinstance(expression, HIRVariableExpression):
            pointer, type_ref = env[expression.name]
            type_name = self._type(type_ref)
            value = self._b.temp('load')
            self._b.emit(f'{value} = load {type_name}, ptr {pointer}')
            if (
                type_ref.borrow is not None
                and type_ref.name not in self.views
                and not self._is_slice(type_ref)
                and type_ref.array_size is None
                and expression.read_type is not None
            ):
                read_type = self._type(expression.read_type)
                loaded = self._b.temp('borrowed')
                self._b.emit(f'{loaded} = load {read_type}, ptr {value}')
                return LLVMValue(read_type, loaded, expression.read_type)
            return LLVMValue(type_name, value, type_ref)
        if isinstance(expression, HIRFieldAccessExpression):
            if isinstance(expression.target, HIRCallExpression):
                target = self._expression(expression.target, env)
                owner = self.types.get(expression.owner_type_name)
                if owner is None:
                    raise LLVMLoweringError(
                        f'Unknown field owner {expression.owner_type_name}.', expression.span
                    )
                index = next(
                    i for i, field in enumerate(owner.fields)
                    if field.name == expression.field_name
                )
                type_ref = owner.fields[index].type_ref
                type_name = self._type(type_ref)
                value = self._b.temp('field')
                self._b.emit(
                    f'{value} = extractvalue {target.type_name} {target.operand}, {index}'
                )
                return LLVMValue(type_name, value, type_ref)
            pointer, type_ref = self._lvalue(expression, env)
            type_name = self._type(type_ref)
            value = self._b.temp('field')
            self._b.emit(f'{value} = load {type_name}, ptr {pointer}')
            return LLVMValue(type_name, value, type_ref)
        if isinstance(expression, HIRIndexExpression):
            pointer, type_ref = self._lvalue(expression, env)
            type_name = self._type(type_ref)
            value = self._b.temp('item')
            self._b.emit(f'{value} = load {type_name}, ptr {pointer}')
            return LLVMValue(type_name, value, type_ref)
        if isinstance(expression, HIRBorrowExpression):
            return self._borrow(expression, env)
        if isinstance(expression, HIRMaybeUninitWriteExpression):
            pointer = self._maybe_uninit_slot_pointer(expression.slot, env)
            value = self._coerce(
                self._expression(expression.value, env),
                expression.value.type_ref,
            )
            self._b.emit(f'store {value.type_name} {value.operand}, ptr {pointer}')
            return LLVMValue('void', '', expression.type_ref)
        if isinstance(expression, HIRMaybeUninitTakeExpression):
            pointer = self._maybe_uninit_slot_pointer(expression.slot, env)
            type_name = self._type(expression.type_ref)
            value = self._b.temp('take')
            self._b.emit(f'{value} = load {type_name}, ptr {pointer}')
            return LLVMValue(type_name, value, expression.type_ref)
        if isinstance(expression, HIRMaybeUninitBorrowExpression):
            pointer = self._maybe_uninit_slot_pointer(expression.slot, env)
            return LLVMValue('ptr', pointer, expression.type_ref)
        if isinstance(expression, HIRDereferenceExpression):
            pointer = self._expression(expression.expr, env)
            type_name = self._type(expression.type_ref)
            value = self._b.temp('deref')
            self._b.emit(f'{value} = load {type_name}, ptr {pointer.operand}')
            return LLVMValue(type_name, value, expression.type_ref)
        if isinstance(expression, HIRRawAddressExpression):
            if isinstance(expression.expr, HIRVariableExpression):
                storage, source_type = env[expression.expr.name]
                if source_type.borrow is not None:
                    pointer = self._b.temp('raw')
                    self._b.emit(f'{pointer} = load ptr, ptr {storage}')
                    return LLVMValue('ptr', pointer, expression.type_ref)
            pointer, _ = self._lvalue(expression.expr, env)
            return LLVMValue('ptr', pointer, expression.type_ref)
        if isinstance(expression, HIRPointerOffsetExpression):
            pointer = self._expression(expression.pointer, env)
            offset = self._expression(expression.offset, env)
            offset64 = self._integer_as_i64(offset)
            result = self._b.temp('ptr.offset')
            element = self._element_type(expression.type_ref)
            self._b.emit(
                f'{result} = getelementptr {self._type(element)}, ptr '
                f'{pointer.operand}, i64 {offset64}'
            )
            return LLVMValue('ptr', result, expression.type_ref)
        if isinstance(expression, HIRPointerCastExpression):
            pointer = self._expression(expression.pointer, env)
            return LLVMValue('ptr', pointer.operand, expression.type_ref)
        if isinstance(expression, HIRSliceExpression):
            return self._slice(expression, env, mutable=True)
        if isinstance(expression, HIRInitializedSliceExpression):
            pointer = self._expression(expression.pointer, env)
            length = self._expression(expression.length, env)
            length = LLVMValue('i64', self._integer_as_i64(length), TypeReference('usize'))
            slice_type = self._type(expression.type_ref)
            first = self._b.temp('slice')
            result = self._b.temp('slice')
            self._b.emit(
                f'{first} = insertvalue {slice_type} poison, ptr {pointer.operand}, 0'
            )
            self._b.emit(
                f'{result} = insertvalue {slice_type} {first}, i64 {length.operand}, 1'
            )
            return LLVMValue(slice_type, result, expression.type_ref)
        if isinstance(expression, HIRCompositeExpression):
            return self._composite(expression, env)
        if isinstance(expression, HIRUnaryExpression):
            value = self._expression(expression.expr, env)
            if expression.operator == '-':
                if expression.type_ref.name in {'f32', 'f64'}:
                    result = self._b.temp('negate')
                    self._b.emit(f'{result} = fneg {value.type_name} {value.operand}')
                else:
                    result = self._b.temp('negate')
                    self._b.emit(f'{result} = sub {value.type_name} 0, {value.operand}')
                return LLVMValue(value.type_name, result, expression.type_ref)
            result = self._b.temp('bit.not')
            self._b.emit(f'{result} = xor {value.type_name} {value.operand}, -1')
            return LLVMValue(value.type_name, result, expression.type_ref)
        if isinstance(expression, HIRCallExpression):
            return self._call(expression, env)
        if isinstance(expression, HIRCatchExpression):
            return self._catch_expression(expression, env)
        if isinstance(expression, HIRStructLiteralExpression):
            return self._struct_literal(expression, env)
        if isinstance(expression, (HIRArrayLiteralExpression, HIRArrayRepeatExpression)):
            type_name = self._type(expression.type_ref)
            slot = self._b.alloca(type_name, 'array')
            self._initialize_array(expression, slot, env)
            value = self._b.temp('array')
            self._b.emit(f'{value} = load {type_name}, ptr {slot}')
            return LLVMValue(type_name, value, expression.type_ref)
        if isinstance(expression, HIREnumConstructExpression):
            return self._enum_construct(expression, env)
        if isinstance(expression, HIRMatch):
            result_type = self._type(expression.type_ref)
            result_slot = self._b.alloca(result_type, 'match.result')
            self._match(expression, env, result_slot)
            result = self._b.temp('match.result')
            self._b.emit(f'{result} = load {result_type}, ptr {result_slot}')
            return LLVMValue(result_type, result, expression.type_ref)
        raise LLVMLoweringError(
            f'Unsupported HIR expression {type(expression).__name__}.', expression.span
        )

    def _maybe_uninit_slot_pointer(self, expression: HIRExpression, env) -> str:
        if isinstance(expression, HIRVariableExpression):
            storage, type_ref = env[expression.name]
            if type_ref.borrow is not None:
                pointer = self._b.temp('slot.ptr')
                self._b.emit(f'{pointer} = load ptr, ptr {storage}')
                return pointer
        pointer, _ = self._lvalue(expression, env)
        return pointer

    def _lvalue(self, expression: HIRExpression, env) -> tuple[str, TypeReference]:
        if isinstance(expression, HIRVariableExpression):
            return env[expression.name]
        if isinstance(expression, HIRFieldAccessExpression):
            target_ptr, target_type = self._lvalue_target(expression.target, env)
            owner = self.views.get(expression.owner_type_name) or self.types.get(expression.owner_type_name)
            if owner is None:
                raise LLVMLoweringError(
                    f'Unknown field owner {expression.owner_type_name}.', expression.span
                )
            fields = owner.fields
            index = next(i for i, field in enumerate(fields) if field.name == expression.field_name)
            pointer = self._b.temp('field.ptr')
            self._b.emit(
                f'{pointer} = getelementptr inbounds {self._named_type(expression.owner_type_name)}, '
                f'ptr {target_ptr}, i32 0, i32 {index}'
            )
            field_type = fields[index].type_ref
            if expression.from_view and not self._is_slice(field_type) and field_type.array_size is None:
                indirect = self._b.temp('view.ptr')
                self._b.emit(f'{indirect} = load ptr, ptr {pointer}')
                return indirect, field_type
            return pointer, field_type
        if isinstance(expression, HIRIndexExpression):
            index = self._expression(expression.index, env)
            index_operand = self._integer_as_i64(index)
            target_type = expression.target.type_ref
            element_type = self._element_type(target_type)
            if self._is_slice(target_type):
                target = self._expression(expression.target, env)
                data = self._b.temp('slice.data')
                self._b.emit(f'{data} = extractvalue {target.type_name} {target.operand}, 0')
                pointer = self._b.temp('item.ptr')
                self._b.emit(f'{pointer} = getelementptr {self._type(element_type)}, ptr {data}, i64 {index_operand}')
                return pointer, element_type
            target_ptr, _ = self._lvalue_target(expression.target, env)
            pointer = self._b.temp('item.ptr')
            if target_type.array_size is not None and target_type.borrow is None:
                self._b.emit(
                    f'{pointer} = getelementptr inbounds {self._type(target_type)}, ptr {target_ptr}, '
                    f'i32 0, i64 {index_operand}'
                )
            else:
                self._b.emit(f'{pointer} = getelementptr {self._type(element_type)}, ptr {target_ptr}, i64 {index_operand}')
            return pointer, element_type
        if isinstance(expression, HIRDereferenceExpression):
            if isinstance(expression.expr, HIRVariableExpression):
                storage, source_type = env[expression.expr.name]
                if (
                    source_type.borrow is not None
                    and source_type.name not in self.views
                    and not self._is_slice(source_type)
                    and source_type.array_size is None
                ):
                    pointer = self._b.temp('borrow.ptr')
                    self._b.emit(f'{pointer} = load ptr, ptr {storage}')
                    return pointer, expression.type_ref
            pointer = self._expression(expression.expr, env)
            return pointer.operand, expression.type_ref
        raise LLVMLoweringError(
            f'Expression {type(expression).__name__} is not assignable.', expression.span
        )

    def _lvalue_target(self, expression: HIRExpression, env) -> tuple[str, TypeReference]:
        if (
            isinstance(expression, HIRVariableExpression)
            and expression.type_ref.name in self.views
        ):
            return env[expression.name]
        if expression.type_ref.borrow is not None and not isinstance(expression, HIRBorrowExpression):
            value = self._borrow_argument(expression, env)
            return value.operand, self._element_type(expression.type_ref)
        return self._lvalue(expression, env)

    def _literal(self, expression: HIRLiteralExpression) -> LLVMValue:
        type_name = self._type(expression.type_ref)
        if expression.literal_type == 'null':
            operand = 'null'
        elif expression.literal_type == 'str':
            data = str(expression.value).encode('utf-8')
            name = self._string(data)
            operand = (
                f'{{ ptr getelementptr inbounds ([{len(data) + 1} x i8], ptr {name}, i32 0, i32 0), '
                f'i64 {len(data)} }}'
            )
        elif expression.literal_type == 'bool':
            operand = 'true' if expression.value else 'false'
        elif expression.literal_type in {'f32', 'f64'}:
            operand = str(float(expression.value))
        else:
            operand = str(int(expression.value))
        return LLVMValue(type_name, operand, expression.type_ref)

    def _composite(self, expression: HIRCompositeExpression, env) -> LLVMValue:
        left = self._expression(expression.left, env)
        operator = expression.operator
        result_type = self._type(expression.type_ref)
        if operator in {'&&', '||'}:
            result_slot = self._b.alloca('i1', 'logical.result')
            short_value = 'false' if operator == '&&' else 'true'
            self._b.emit(f'store i1 {short_value}, ptr {result_slot}')
            right_label = self._b.label('logical.right')
            merge_label = self._b.label('logical.merge')
            if operator == '&&':
                self._b.terminate(
                    f'br i1 {left.operand}, label %{right_label}, label %{merge_label}'
                )
            else:
                self._b.terminate(
                    f'br i1 {left.operand}, label %{merge_label}, label %{right_label}'
                )
            self._b.start(right_label)
            right = self._expression(expression.right, env)
            self._b.emit(f'store i1 {right.operand}, ptr {result_slot}')
            self._b.branch(merge_label)
            self._b.start(merge_label)
            result = self._b.temp('logical')
            self._b.emit(f'{result} = load i1, ptr {result_slot}')
            return LLVMValue(result_type, result, expression.type_ref)
        right = self._expression(expression.right, env)
        left_name = expression.left.type_ref.name
        if left_name == 'str':
            return self._string_compare(left, right, operator, expression.type_ref)
        enum_declaration = self.types.get(left_name)
        if isinstance(enum_declaration, HIREnumDeclaration):
            left_tag = self._b.temp('enum.tag')
            right_tag = self._b.temp('enum.tag')
            self._b.emit(f'{left_tag} = extractvalue {left.type_name} {left.operand}, 0')
            self._b.emit(f'{right_tag} = extractvalue {right.type_name} {right.operand}, 0')
            value = self._b.temp('enum.compare')
            predicate = 'eq' if operator == '==' else 'ne'
            self._b.emit(f'{value} = icmp {predicate} i32 {left_tag}, {right_tag}')
            return LLVMValue(result_type, value, expression.type_ref)
        float_op = left_name in {'f32', 'f64'}
        signed = (
            left_name in BUILTIN_TYPE_SPECS
            and BUILTIN_TYPE_SPECS[left_name].family in SIGNED_FAMILIES
        )
        if operator in {'+', '-', '*', '/', '%'}:
            # Integer overflow wraps; division by zero and MIN / -1 are undefined.
            instruction = (
                {'+': 'fadd', '-': 'fsub', '*': 'fmul', '/': 'fdiv', '%': 'frem'} if float_op
                else {'+': 'add', '-': 'sub', '*': 'mul',
                      '/': 'sdiv' if signed else 'udiv', '%': 'srem' if signed else 'urem'}
            )[operator]
        elif operator in {'&', '|', '^'}:
            instruction = {'&': 'and', '|': 'or', '^': 'xor'}[operator]
        elif operator in {'<<', '>>'}:
            bits = BUILTIN_TYPE_SPECS[left_name].bits
            too_large = self._b.temp('shift.large')
            safe_count = self._b.temp('shift.count')
            shifted = self._b.temp('shifted')
            value = self._b.temp('shift')
            # Compare the count in its own type: narrowing it first could wrap a
            # large count into range.
            self._b.emit(
                f'{too_large} = icmp uge {right.type_name} {right.operand}, {bits}'
            )
            self._b.emit(
                f'{safe_count} = select i1 {too_large}, {right.type_name} 0, '
                f'{right.type_name} {right.operand}'
            )
            safe_count = self._coerce(
                LLVMValue(right.type_name, safe_count, right.type_ref), expression.left.type_ref
            ).operand
            instruction = (
                'shl' if operator == '<<'
                else 'ashr' if BUILTIN_TYPE_SPECS[left_name].family in {'signed', 'endian_signed'}
                else 'lshr'
            )
            self._b.emit(
                f'{shifted} = {instruction} {left.type_name} {left.operand}, {safe_count}'
            )
            self._b.emit(
                f'{value} = select i1 {too_large}, {left.type_name} 0, '
                f'{left.type_name} {shifted}'
            )
            return LLVMValue(result_type, value, expression.type_ref)
        else:
            if float_op:
                instruction = {'==': 'fcmp oeq', '!=': 'fcmp une', '<': 'fcmp olt', '<=': 'fcmp ole', '>': 'fcmp ogt', '>=': 'fcmp oge'}[operator]
            else:
                instruction = {'==': 'icmp eq', '!=': 'icmp ne', '<': f'icmp {"slt" if signed else "ult"}', '<=': f'icmp {"sle" if signed else "ule"}', '>': f'icmp {"sgt" if signed else "ugt"}', '>=': f'icmp {"sge" if signed else "uge"}'}[operator]
        value = self._b.temp('op')
        self._b.emit(f'{value} = {instruction} {left.type_name} {left.operand}, {right.operand}')
        return LLVMValue(result_type, value, expression.type_ref)

    def _call(
        self, call: HIRCallExpression, env, *, read_borrow: bool = True
    ) -> LLVMValue:
        if call.target.kind == 'len':
            return self._len(call, env)
        if call.target.kind == 'builtin_conversion':
            return self._conversion(call, env)
        arguments: list[LLVMValue] = []
        if call.target.kind == 'method':
            if call.implicit_self_argument is not None:
                if call.target.self_parameter is None:
                    raise LLVMLoweringError(
                        f'Method {call.target.name} has no self parameter.', call.span
                    )
                arguments.append(
                    self._argument(
                        call.implicit_self_argument,
                        call.target.self_parameter.type_ref,
                        env,
                    )
                )
            elif call.receiver is not None:
                pointer, type_ref = self._lvalue(call.receiver, env)
                arguments.append(LLVMValue('ptr', pointer, TypeReference(type_ref.name, borrow='inout')))
        arguments.extend(
            self._argument(argument, parameter.type_ref, env)
            for parameter, argument in zip(call.target.parameters, call.arguments)
        )
        name = call.target.name
        candidate = self._inline_candidate(call)
        if candidate is not None:
            value = self._inline_call(call, candidate, arguments)
            return self._read_call_borrow(call, value) if read_borrow else value
        args = ', '.join(f'{argument.type_name} {argument.operand}' for argument in arguments)
        return_type = self._function_call_return_type(call)
        if return_type == 'void':
            self._b.emit(f'call void @{quoted(name)}({args})')
            return LLVMValue('void', '', call.type_ref)
        result = self._b.temp('call')
        self._b.emit(f'{result} = call {return_type} @{quoted(name)}({args})')
        if self._returns_errors(call.target.name, call.target.raises):
            value = self._unwrap_call(call, result, return_type)
            return self._read_call_borrow(call, value) if read_borrow else value
        value = LLVMValue(self._type(call.type_ref), result, call.type_ref)
        return self._read_call_borrow(call, value) if read_borrow else value

    def _read_call_borrow(
        self, call: HIRCallExpression, value: LLVMValue
    ) -> LLVMValue:
        if (
            call.type_ref.borrow is None
            or call.type_ref.name in self.views
            or self._is_slice(call.type_ref)
            or call.type_ref.array_size is not None
            or call.read_type is None
        ):
            return value
        read_type = self._type(call.read_type)
        loaded = self._b.temp('call.borrowed')
        self._b.emit(f'{loaded} = load {read_type}, ptr {value.operand}')
        return LLVMValue(read_type, loaded, call.read_type)

    def _inline_candidate(self, call: HIRCallExpression) -> InlineCandidate | None:
        if (
            not self.effect_inlining
            or self.module.debug
            or self.module.optimization == 0
            or call.target.extern
        ):
            return None
        candidate = self.inline_candidates.get(call.target.name)
        if candidate is None:
            return None
        active_names = {self._b.function_name}
        active_names.update(frame.name for frame in self._b.inline_frames)
        if candidate.name in active_names:
            return None
        if len(self._b.inline_frames) >= self.INLINE_DEPTH_LIMIT:
            return None
        if self._b.inline_cost + candidate.cost > self.INLINE_COST_LIMIT:
            return None
        return candidate

    def _inline_call(
        self,
        call: HIRCallExpression,
        candidate: InlineCandidate,
        arguments: list[LLVMValue],
    ) -> LLVMValue:
        declaration = candidate.declaration
        symbols = []
        if declaration.self_parameter is not None:
            symbols.append(declaration.self_parameter)
        symbols.extend(declaration.parameters)
        if len(symbols) != len(arguments):
            raise LLVMLoweringError(
                f'Inline call to {candidate.name} has an invalid argument count.',
                call.span,
            )

        inline_env = dict(self.global_env)
        for symbol, argument in zip(symbols, arguments):
            type_name = self._parameter_type(symbol.type_ref)
            slot = self._b.alloca(type_name, 'inline.arg')
            argument = self._coerce(argument, symbol.type_ref)
            self._b.emit(f'store {type_name} {argument.operand}, ptr {slot}')
            inline_env[symbol.name] = (slot, symbol.type_ref)

        return_type = self._type(declaration.return_type)
        return_slot = None
        if return_type != 'void':
            return_slot = self._b.alloca(return_type, 'inline.result')
        continuation = self._b.label('inline.success')
        frame = InlineFrame(declaration, candidate.name, continuation, return_slot)
        self._b.inline_frames.append(frame)
        self._b.inline_cost += candidate.cost
        try:
            self._statements(declaration.body, inline_env)
            if not self._b.terminated:
                if return_type != 'void':
                    raise LLVMLoweringError(
                        f'Inlined function {candidate.name} may complete without a value.',
                        declaration.span,
                    )
                self._b.branch(continuation)
        finally:
            self._b.inline_frames.pop()
        self._b.start(continuation)
        if return_type == 'void':
            return LLVMValue('void', '', call.type_ref)
        result = self._b.temp('inline.value')
        self._b.emit(f'{result} = load {return_type}, ptr {return_slot}')
        return LLVMValue(return_type, result, call.type_ref)

    def _unwrap_call(self, call, result: str, result_type: str) -> LLVMValue:
        ok = self._b.temp('call.ok')
        self._b.emit(f'{ok} = extractvalue {result_type} {result}, 0')
        success = self._b.label('call.success')
        failure = self._b.label('call.error')
        self._b.terminate(f'br i1 {ok}, label %{success}, label %{failure}')
        self._b.start(failure)
        tag = self._b.temp('call.tag')
        payload = self._b.temp('call.payload')
        self._b.emit(f'{tag} = extractvalue {result_type} {result}, 1')
        self._b.emit(f'{payload} = extractvalue {result_type} {result}, 2')
        layout = self._payload_type(error.name for error in call.target.raises)
        self._propagate_error(
            tag, ErrorPayload(payload, layout.type_name, layout.size, layout.align),
            fatal_errors=call.fatal_errors, fatal_site=call.fatal_site,
            raised=tuple(error.name for error in call.target.raises),
            crossed=call.target.name in self.fatal_crossings,
        )
        self._b.start(success)
        value_type = self._type(call.type_ref)
        if value_type == 'void':
            return LLVMValue('void', '', call.type_ref)
        value = self._b.temp('call.value')
        self._b.emit(f'{value} = extractvalue {result_type} {result}, 3')
        return LLVMValue(value_type, value, call.type_ref)

    def _borrow(self, expression: HIRBorrowExpression, env) -> LLVMValue:
        if isinstance(expression.expr, HIRSliceExpression):
            return self._slice(expression.expr, env, borrow_mode_can_write(expression.mode))
        if expression.type_ref.name in self.views:
            return self._view_borrow(expression, env)
        if expression.expr.type_ref.borrow is not None:
            return self._borrow_argument(expression.expr, env)
        if self._is_slice(expression.expr.type_ref):
            return self._expression(expression.expr, env)
        pointer, _ = self._lvalue(expression.expr, env)
        return LLVMValue('ptr', pointer, expression.type_ref)

    def _argument(self, expression, expected_type, env) -> LLVMValue:
        if expected_type.borrow is not None:
            if expected_type.name in self.views and isinstance(expression, HIRBorrowExpression):
                return self._view_borrow(expression, env, expected_type.name)
            return self._borrow_argument(expression, env)
        return self._coerce(self._expression(expression, env), expected_type)

    def _borrow_argument(self, expression, env) -> LLVMValue:
        if isinstance(expression, HIRBorrowExpression):
            return self._borrow(expression, env)
        if isinstance(expression, HIRVariableExpression) and expression.type_ref.borrow is not None:
            slot, type_ref = env[expression.name]
            type_name = self._type(type_ref)
            value = self._b.temp('borrow')
            self._b.emit(f'{value} = load {type_name}, ptr {slot}')
            return LLVMValue(type_name, value, type_ref)
        if isinstance(expression, HIRCallExpression):
            return self._call(expression, env, read_borrow=False)
        return self._expression(expression, env)

    def _slice(self, expression: HIRSliceExpression, env, mutable: bool) -> LLVMValue:
        target_type = expression.target.type_ref
        element_type = self._element_type(target_type)
        start = LLVMValue('i64', '0', TypeReference('usize')) if expression.start is None else self._expression(expression.start, env)
        start64 = self._integer_as_i64(start)
        if self._is_slice(target_type):
            target = self._expression(expression.target, env)
            data = self._b.temp('slice.data')
            total = self._b.temp('slice.len')
            self._b.emit(f'{data} = extractvalue {target.type_name} {target.operand}, 0')
            self._b.emit(f'{total} = extractvalue {target.type_name} {target.operand}, 1')
        else:
            data, _ = self._lvalue_target(expression.target, env)
            total = str(target_type.array_size)
        pointer = data
        if start.operand != '0':
            pointer = self._b.temp('slice.start')
            self._b.emit(f'{pointer} = getelementptr {self._type(element_type)}, ptr {data}, i64 {start64}')
        if expression.end is None:
            length = total
            if start.operand != '0':
                length = self._b.temp('slice.length')
                self._b.emit(f'{length} = sub i64 {total}, {start64}')
        else:
            end64 = self._integer_as_i64(self._expression(expression.end, env))
            length = self._b.temp('slice.length')
            self._b.emit(f'{length} = sub i64 {end64}, {start64}')
        slice_type = self._type(expression.type_ref)
        first = self._b.temp('slice')
        value = self._b.temp('slice')
        self._b.emit(f'{first} = insertvalue {slice_type} poison, ptr {pointer}, 0')
        self._b.emit(f'{value} = insertvalue {slice_type} {first}, i64 {length}, 1')
        return LLVMValue(slice_type, value, expression.type_ref)

    def _struct_literal(self, expression: HIRStructLiteralExpression, env) -> LLVMValue:
        declaration = self.types[expression.type_ref.name]
        values = {field.name: self._expression(field.expr, env) for field in expression.fields}
        current = 'zeroinitializer'
        type_name = self._type(expression.type_ref)
        for index, field in enumerate(declaration.fields):
            if field.name not in values:
                continue
            next_value = self._b.temp('struct')
            value = self._coerce(values[field.name], field.type_ref)
            self._b.emit(f'{next_value} = insertvalue {type_name} {current}, {value.type_name} {value.operand}, {index}')
            current = next_value
        return LLVMValue(type_name, current, expression.type_ref)

    def _initialize_array(self, expression, slot: str, env) -> None:
        array_type = self._type(expression.type_ref)
        element_type = self._element_type(expression.type_ref)

        def element_pointer(index: str) -> str:
            pointer = self._b.temp('array.item')
            self._b.emit(
                f'{pointer} = getelementptr inbounds {array_type}, ptr {slot}, i32 0, i64 {index}'
            )
            return pointer

        if isinstance(expression, HIRArrayLiteralExpression):
            for index, element in enumerate(expression.elements):
                value = self._coerce(self._expression(element, env), element_type)
                self._b.emit(f'store {value.type_name} {value.operand}, ptr {element_pointer(str(index))}')
            return
        repeated = expression.value
        if isinstance(repeated, HIRLiteralExpression) and repeated.value in (0, False):
            self._b.emit(f'store {array_type} zeroinitializer, ptr {slot}')
            return
        value = self._coerce(self._expression(repeated, env), element_type)
        counter = self._b.alloca('i64', 'array.index')
        self._b.emit(f'store i64 0, ptr {counter}')
        condition_label = self._b.label('array.cond')
        body_label = self._b.label('array.body')
        end_label = self._b.label('array.end')
        self._b.branch(condition_label)
        self._b.start(condition_label)
        index = self._b.temp('array.index')
        self._b.emit(f'{index} = load i64, ptr {counter}')
        more = self._b.temp('array.more')
        self._b.emit(f'{more} = icmp ult i64 {index}, {expression.count}')
        self._b.terminate(f'br i1 {more}, label %{body_label}, label %{end_label}')
        self._b.start(body_label)
        self._b.emit(f'store {value.type_name} {value.operand}, ptr {element_pointer(index)}')
        following = self._b.temp('array.next')
        self._b.emit(f'{following} = add i64 {index}, 1')
        self._b.emit(f'store i64 {following}, ptr {counter}')
        self._b.branch(condition_label)
        self._b.start(end_label)

    def _enum_construct(self, expression: HIREnumConstructExpression, env) -> LLVMValue:
        declaration = self.types[expression.enum_name]
        assert isinstance(declaration, HIREnumDeclaration)
        variant = declaration.variants[expression.discriminant]
        enum_type = self._type(expression.type_ref)
        slot = self._b.alloca(enum_type, 'enum')
        self._b.emit(f'store {enum_type} zeroinitializer, ptr {slot}')
        tag_ptr = self._b.temp('enum.tag.ptr')
        self._b.emit(
            f'{tag_ptr} = getelementptr inbounds {enum_type}, ptr {slot}, i32 0, i32 0'
        )
        self._b.emit(f'store i32 {expression.discriminant}, ptr {tag_ptr}')
        payload_ptr = self._b.temp('enum.payload.ptr')
        self._b.emit(
            f'{payload_ptr} = getelementptr inbounds {enum_type}, ptr {slot}, i32 0, i32 1'
        )
        variant_type = self._enum_variant_type(declaration.name, variant.name)
        payload = 'zeroinitializer'
        for index, (field, argument) in enumerate(zip(variant.fields, expression.arguments)):
            value = self._coerce(self._expression(argument, env), field.type_ref)
            updated = self._b.temp('enum.payload')
            self._b.emit(
                f'{updated} = insertvalue {variant_type} {payload}, '
                f'{value.type_name} {value.operand}, {index}'
            )
            payload = updated
        self._b.emit(f'store {variant_type} {payload}, ptr {payload_ptr}')
        result = self._b.temp('enum')
        self._b.emit(f'{result} = load {enum_type}, ptr {slot}')
        return LLVMValue(enum_type, result, expression.type_ref)

    def _view_borrow(self, expression, env, view_name: str | None = None) -> LLVMValue:
        view_name = view_name or expression.type_ref.name
        declaration = self.views[view_name]
        current = 'zeroinitializer'
        type_name = self._named_type(view_name)
        for index, field in enumerate(declaration.fields):
            field_expr = HIRFieldAccessExpression(
                target=expression.expr, field_name=field.name,
                owner_type_name=expression.expr.type_ref.name,
                type_ref=field.type_ref, read_type=field.type_ref,
            )
            pointer, _ = self._lvalue(field_expr, env)
            value = self._b.temp('view')
            self._b.emit(f'{value} = insertvalue {type_name} {current}, ptr {pointer}, {index}')
            current = value
        return LLVMValue(type_name, current, expression.type_ref)

    def _conversion(self, call, env) -> LLVMValue:
        source = self._expression(call.arguments[0], env)
        target_type = self._type(call.type_ref)
        source_name = call.arguments[0].type_ref.name
        target_name = call.type_ref.name
        source_spec = BUILTIN_TYPE_SPECS[source_name]
        target_spec = BUILTIN_TYPE_SPECS[target_name]
        if (
            target_spec.family == 'raw'
            and source_spec.family in {'signed', 'unsigned', 'endian_signed'}
            and source_spec.bits == target_spec.bits
        ):
            needs_swap = (
                source_name == 'le_i32'
                or (source_name != 'be_i32' and sys.byteorder == 'little')
            )
            if needs_swap and source_spec.bits > 8:
                value = self._b.temp('byteswap')
                self._b.emit(
                    f'{value} = call i{source_spec.bits} @llvm.bswap.i{source_spec.bits}'
                    f'(i{source_spec.bits} {source.operand})'
                )
                return LLVMValue(target_type, value, call.type_ref)
            return LLVMValue(target_type, source.operand, call.type_ref)
        if source.operand.lstrip('-').isdigit() and target_spec.family in INTEGER_FAMILIES:
            # A literal operand may be spelled in a wider type than its own.
            value = str(wrap_integer(int(source.operand), target_name))
            return LLVMValue(target_type, value, call.type_ref)
        if source.type_name == target_type:
            return LLVMValue(target_type, source.operand, call.type_ref)
        value = self._b.temp('cast')
        if source_spec.family == 'float' and target_spec.family == 'float':
            op = 'fpext' if source_spec.bits < target_spec.bits else 'fptrunc'
        elif source_spec.family == 'float':
            op = 'fptosi' if target_spec.family in {'signed', 'endian_signed'} else 'fptoui'
        elif target_spec.family == 'float':
            op = 'sitofp' if source_spec.family in {'signed', 'endian_signed'} else 'uitofp'
        elif source_spec.bits < target_spec.bits:
            op = 'sext' if source_spec.family in {'signed', 'endian_signed'} else 'zext'
        else:
            op = 'trunc'
        self._b.emit(f'{value} = {op} {source.type_name} {source.operand} to {target_type}')
        return LLVMValue(target_type, value, call.type_ref)

    def _coerce(self, value: LLVMValue, target_ref: TypeReference) -> LLVMValue:
        target_type = self._type(target_ref)
        if value.type_name == target_type:
            return LLVMValue(target_type, value.operand, target_ref)
        source_spec = BUILTIN_TYPE_SPECS.get(value.type_ref.name)
        target_spec = BUILTIN_TYPE_SPECS.get(target_ref.name)
        if source_spec is None or target_spec is None:
            raise LLVMLoweringError(
                f'Cannot coerce {value.type_name} to {target_type} during LLVM lowering.',
                target_ref.span,
            )
        if value.operand.lstrip('-').isdigit() and target_spec.family != 'float':
            return LLVMValue(target_type, value.operand, target_ref)
        result = self._b.temp('coerce')
        if source_spec.family == 'float' and target_spec.family == 'float':
            operation = 'fpext' if source_spec.bits < target_spec.bits else 'fptrunc'
        elif source_spec.family == 'float':
            operation = 'fptosi' if target_spec.family in {'signed', 'endian_signed'} else 'fptoui'
        elif target_spec.family == 'float':
            operation = 'sitofp' if source_spec.family in {'signed', 'endian_signed'} else 'uitofp'
        elif source_spec.bits < target_spec.bits:
            operation = 'sext' if source_spec.family in {'signed', 'endian_signed'} else 'zext'
        elif source_spec.bits > target_spec.bits:
            operation = 'trunc'
        else:
            return LLVMValue(target_type, value.operand, target_ref)
        self._b.emit(
            f'{result} = {operation} {value.type_name} {value.operand} to {target_type}'
        )
        return LLVMValue(target_type, result, target_ref)

    def _len(self, call, env) -> LLVMValue:
        argument = call.arguments[0]
        inner = argument.expr if isinstance(argument, HIRBorrowExpression) else argument
        if isinstance(inner, HIRSliceExpression):
            value = self._slice(inner, env, True)
            length = self._b.temp('len')
            self._b.emit(f'{length} = extractvalue {value.type_name} {value.operand}, 1')
            return LLVMValue('i64', length, call.type_ref)
        if inner.type_ref.array_size is not None:
            return LLVMValue('i64', str(inner.type_ref.array_size), call.type_ref)
        value = self._expression(inner, env)
        length = self._b.temp('len')
        self._b.emit(f'{length} = extractvalue {value.type_name} {value.operand}, 1')
        return LLVMValue(self._type(call.type_ref), length, call.type_ref)

    def _print(self, statement: HIRPrint, env) -> None:
        if isinstance(statement.expr, HIRFormattedStringExpression):
            parts = statement.expr.parts
            format_text = ''
            values: list[LLVMValue] = []
            for part in parts:
                if isinstance(part, str):
                    format_text += part.replace('%', '%%')
                else:
                    value = self._expression(part, env)
                    spec, promoted = self._printf_value(value)
                    format_text += spec
                    values.extend(promoted)
        else:
            value = self._expression(statement.expr, env)
            spec, values = self._printf_value(value)
            label = statement.label or self._expression_label(statement.expr)
            label = label.replace('%', '%%')
            format_text = f'{label} = {spec}' if label else spec
        format_text += '\n'
        format_ptr = self._cstring_pointer(format_text)
        arguments = ''.join(f', {value.type_name} {value.operand}' for value in values)
        self._b.emit(f'call i32 (ptr, ...) @printf(ptr {format_ptr}{arguments})')

    def _printf_value(self, value: LLVMValue) -> tuple[str, list[LLVMValue]]:
        name = value.type_ref.name
        if name == 'str':
            data = self._b.temp('str.data')
            length = self._b.temp('str.len')
            self._b.emit(f'{data} = extractvalue %jack.str {value.operand}, 0')
            self._b.emit(f'{length} = extractvalue %jack.str {value.operand}, 1')
            precision = self._b.temp('str.precision')
            self._b.emit(f'{precision} = trunc i64 {length} to i32')
            return '%.*s', [LLVMValue('i32', precision, TypeReference('i32')), LLVMValue('ptr', data, TypeReference('str'))]
        spec = BUILTIN_TYPE_SPECS[name]
        if name == 'bool':
            true_ptr = self._cstring_pointer('true')
            false_ptr = self._cstring_pointer('false')
            selected = self._b.temp('bool.text')
            self._b.emit(f'{selected} = select i1 {value.operand}, ptr {true_ptr}, ptr {false_ptr}')
            return '%s', [LLVMValue('ptr', selected, TypeReference('str'))]
        if spec.family == 'float':
            if value.type_name == 'float':
                promoted = self._b.temp('float')
                self._b.emit(f'{promoted} = fpext float {value.operand} to double')
                value = LLVMValue('double', promoted, value.type_ref)
            return ('%.17g' if name == 'f64' else '%.9g'), [value]
        if spec.bits < 32:
            promoted = self._b.temp('integer')
            op = 'sext' if spec.family in {'signed', 'endian_signed'} else 'zext'
            self._b.emit(f'{promoted} = {op} {value.type_name} {value.operand} to i32')
            value = LLVMValue('i32', promoted, value.type_ref)
        if spec.family == 'raw':
            suffix = 'llx' if spec.bits == 64 else 'x'
            return f'0x%0{spec.printf_width}{suffix}', [value]
        if spec.family in {'unsigned'}:
            return ('%llu' if spec.bits == 64 else '%u'), [value]
        return ('%lld' if spec.bits == 64 else '%d'), [value]

    def _string_compare(self, left, right, operator, result_ref) -> LLVMValue:
        left_data, left_len = self._str_parts(left)
        right_data, right_len = self._str_parts(right)
        lengths = self._b.temp('str.lengths')
        self._b.emit(f'{lengths} = icmp eq i64 {left_len}, {right_len}')
        compared = self._b.temp('str.compare')
        self._b.emit(f'{compared} = call i32 @memcmp(ptr {left_data}, ptr {right_data}, i64 {left_len})')
        equal_data = self._b.temp('str.equal')
        self._b.emit(f'{equal_data} = icmp eq i32 {compared}, 0')
        equal = self._b.temp('str.equal')
        self._b.emit(f'{equal} = and i1 {lengths}, {equal_data}')
        if operator == '!=':
            result = self._b.temp('str.not.equal')
            self._b.emit(f'{result} = xor i1 {equal}, true')
            equal = result
        return LLVMValue('i1', equal, result_ref)

    def _str_parts(self, value):
        data = self._b.temp('str.data')
        length = self._b.temp('str.len')
        self._b.emit(f'{data} = extractvalue %jack.str {value.operand}, 0')
        self._b.emit(f'{length} = extractvalue %jack.str {value.operand}, 1')
        return data, length

    def _load_error_slot(self) -> tuple[str, ErrorPayload]:
        tag = self._b.temp('error.tag')
        payload = self._b.temp('error.payload')
        slot = self.slot_payload
        self._b.emit(f'{tag} = load i32, ptr %jack.error.tag.slot')
        self._b.emit(f'{payload} = load {slot.type_name}, ptr %jack.error.payload.slot')
        return tag, ErrorPayload(payload, slot.type_name, slot.size, slot.align)

    def _propagate_error(
        self, tag: str, payload: ErrorPayload, *,
        fatal_errors: tuple[str, ...] = (), fatal_site: str | None = None,
        raised: tuple[str, ...] | None = None, crossed: bool = True,
    ) -> None:
        """Send an error to the innermost handler, or out of the function. One
        of `fatal_errors` becomes fatal here (D22): the site is recorded and the
        tag marked, so no handler matches it and it reaches the top.

        `raised` lists the errors the tag can carry, when known, and `crossed`
        whether it can also carry one already fatal. When every error it can
        carry becomes fatal here, the tag is marked without testing which it
        is, or after testing only the mark, so the path stays as small as the
        one that propagates."""
        if fatal_errors:
            every_error = raised is not None and set(raised) <= set(fatal_errors)
            if every_error and not crossed:
                self._propagate_error(self._mark_fatal(tag, fatal_site), payload)
                return
            if every_error:
                mark = self._b.temp('fatal.mark')
                self._b.emit(f'{mark} = and i32 {tag}, {FATAL_TAG}')
                is_fatal = self._b.temp('fatal.match')
                self._b.emit(f'{is_fatal} = icmp eq i32 {mark}, 0')
            else:
                is_fatal = None
                for name in fatal_errors:
                    test = self._b.temp('fatal.match')
                    self._b.emit(f'{test} = icmp eq i32 {tag}, {self.error_tags[name]}')
                    if is_fatal is not None:
                        either = self._b.temp('fatal.match')
                        self._b.emit(f'{either} = or i1 {is_fatal}, {test}')
                        test = either
                    is_fatal = test
            fatal_label = self._b.label('fatal')
            normal_label = self._b.label('error.propagate')
            self._b.terminate(f'br i1 {is_fatal}, label %{fatal_label}, label %{normal_label}')
            self._b.start(fatal_label)
            self._propagate_error(self._mark_fatal(tag, fatal_site), payload)
            self._b.start(normal_label)
        self._propagate_error_now(tag, payload)

    def _mark_fatal(self, tag: str, site: str | None) -> str:
        self._declare_fatal_runtime()
        site_pointer = self._string((site or '<unknown>').encode())
        self._b.emit(f'store ptr {site_pointer}, ptr @jack.fatal.site')
        marked = self._b.temp('fatal.tag')
        self._b.emit(f'{marked} = or i32 {tag}, {FATAL_TAG}')
        return marked

    def _declare_fatal_runtime(self) -> None:
        """The site of the last error that became fatal, the error names by tag,
        and the runtime hook that reports one and aborts."""
        if self.fatal_runtime:
            return
        self.fatal_runtime = True
        self.module.declarations.append('declare void @jack_fatal(ptr, ptr) noreturn')
        self.module.globals.append('@jack.fatal.site = internal global ptr null')
        names = ['ptr null']
        for name, _ in sorted(self.error_tags.items(), key=lambda item: item[1]):
            names.append(f'ptr {self._string(name.rsplit("$", 1)[-1].encode())}')
        self.module.globals.append(
            f'@jack.error.names = private unnamed_addr constant [{len(names)} x ptr] '
            f'[{", ".join(names)}]'
        )

    def _report_fatal(self, tag: str) -> None:
        """At the top, a fatal error is reported with where it became fatal, and
        the program aborts (D22)."""
        self._declare_fatal_runtime()
        index = self._b.temp('fatal.index')
        self._b.emit(f'{index} = and i32 {tag}, {FATAL_TAG - 1}')
        wide = self._b.temp('fatal.index')
        self._b.emit(f'{wide} = zext i32 {index} to i64')
        slot = self._b.temp('fatal.name')
        count = len(self.error_tags) + 1
        self._b.emit(
            f'{slot} = getelementptr [{count} x ptr], ptr @jack.error.names, i64 0, i64 {wide}'
        )
        name = self._b.temp('fatal.name')
        self._b.emit(f'{name} = load ptr, ptr {slot}')
        site = self._b.temp('fatal.site')
        self._b.emit(f'{site} = load ptr, ptr @jack.fatal.site')
        self._b.emit(f'call void @jack_fatal(ptr {name}, ptr {site})')
        self._b.terminate('unreachable')

    def _propagate_error_now(self, tag: str, payload: ErrorPayload) -> None:
        if self._b.error_handlers:
            self._ensure_error_slots()
            stored = self._convert_payload(payload, self.slot_payload)
            self._b.emit(f'store i32 {tag}, ptr %jack.error.tag.slot')
            self._b.emit(
                f'store {stored.type_name} {stored.operand}, ptr %jack.error.payload.slot'
            )
            self._b.terminate(f'br label %{self._b.error_handlers[-1]}')
            return
        declaration = self._b.declaration
        if declaration is None and self.program_body_fatal:
            self._report_fatal(tag)
            return
        if declaration is None or not self._returns_errors(self._b.function_name, declaration.raises):
            self._b.emit('call void @abort()')
            self._b.terminate('unreachable')
            return
        result_type = self._function_return_type(declaration, self._b.function_name)
        own = self._convert_payload(
            payload, self._payload_type(error.name for error in declaration.raises)
        )
        first = self._b.temp('error.result')
        second = self._b.temp('error.result')
        third = self._b.temp('error.result')
        self._b.emit(f'{first} = insertvalue {result_type} zeroinitializer, i1 false, 0')
        self._b.emit(f'{second} = insertvalue {result_type} {first}, i32 {tag}, 1')
        self._b.emit(
            f'{third} = insertvalue {result_type} {second}, '
            f'{own.type_name} {own.operand}, 2'
        )
        self._b.terminate(f'ret {result_type} {third}')

    def _return_success(self, value: LLVMValue | None) -> None:
        if self._b.inline_frames:
            frame = self._b.inline_frames[-1]
            if frame.return_slot is not None:
                if value is None:
                    raise LLVMLoweringError(
                        f'Inlined function {frame.name} returned without a value.',
                        frame.declaration.span,
                    )
                self._b.emit(
                    f'store {self._type(frame.declaration.return_type)} '
                    f'{value.operand}, ptr {frame.return_slot}'
                )
            self._b.branch(frame.continuation)
            return
        declaration = self._b.declaration
        if declaration is None:
            self._b.terminate('ret i32 0')
            return
        if not self._returns_errors(self._b.function_name, declaration.raises):
            if self._type(declaration.return_type) == 'void':
                self._b.terminate('ret void')
            else:
                operand = value.operand if value is not None else 'zeroinitializer'
                self._b.terminate(f'ret {self._type(declaration.return_type)} {operand}')
            return
        result_type = self._function_return_type(declaration, self._b.function_name)
        current = self._b.temp('success')
        self._b.emit(f'{current} = insertvalue {result_type} zeroinitializer, i1 true, 0')
        if self._type(declaration.return_type) != 'void' and value is not None:
            next_value = self._b.temp('success')
            self._b.emit(f'{next_value} = insertvalue {result_type} {current}, {value.type_name} {value.operand}, 3')
            current = next_value
        self._b.terminate(f'ret {result_type} {current}')

    def _ensure_error_slots(self) -> None:
        if self._b.has_error_slots:
            return
        self._b.named_alloca('%jack.error.tag.slot', 'i32')
        self._b.named_alloca('%jack.error.payload.slot', self.slot_payload.type_name)
        self._b.has_error_slots = True

    def _collect_error_tags(self, program: HIRProgram) -> None:
        functions = list(self.functions.values())
        for declaration in program.declarations:
            if isinstance(declaration, (HIRTypeDeclaration, HIREnumDeclaration)):
                functions.extend(declaration.methods)
        names = {error.name for function in functions for error in function.raises}
        seen: set[int] = set()

        # Locally caught errors need payload storage even when no signature raises them.
        def visit(value) -> None:
            if isinstance(value, (list, tuple)):
                for item in value:
                    visit(item)
            elif isinstance(value, HIRNode) and id(value) not in seen:
                seen.add(id(value))
                if isinstance(value, HIRRaise):
                    names.add(value.error_type.name)
                elif isinstance(value, HIRTry):
                    names.update(
                        error.name for catch in value.catches for error in catch.error_types
                    )
                elif isinstance(value, HIRCatchExpression):
                    names.update(error.name for arm in value.arms for error in arm.error_types)
                for item in fields(value):
                    if item.name != 'span':
                        visit(getattr(value, item.name))

        visit(program)
        self.error_tags = {name: index + 1 for index, name in enumerate(sorted(names))}

    def _collect_inline_candidates(self, program: HIRProgram) -> None:
        candidates: dict[str, InlineCandidate] = {}
        for declaration in program.declarations:
            if isinstance(declaration, HIRFunctionDeclaration):
                self._add_inline_candidate(candidates, declaration, None)
            elif isinstance(declaration, (HIRTypeDeclaration, HIREnumDeclaration)):
                for method in declaration.methods:
                    self._add_inline_candidate(candidates, method, declaration.name)
        self.inline_candidates = dict(sorted(candidates.items()))

    def _add_inline_candidate(
        self,
        candidates: dict[str, InlineCandidate],
        declaration: HIRFunctionDeclaration,
        owner: str | None,
    ) -> None:
        if declaration.extern or not self._is_monomorphized(declaration, owner):
            return
        if self._type(declaration.return_type) != 'void' and not self._guarantees_exit(
            declaration.body
        ):
            return
        name = self._function_name(declaration, owner)
        cost = self._hir_cost(declaration.body)
        if cost <= self.INLINE_COST_LIMIT:
            candidates[name] = InlineCandidate(declaration, name, cost)

    @staticmethod
    def _is_monomorphized(
        declaration: HIRFunctionDeclaration, owner: str | None
    ) -> bool:
        return '$comptime$' in (owner or declaration.name)

    @classmethod
    def _hir_cost(cls, value) -> int:
        if isinstance(value, (HIRStatement, HIRExpression)):
            cost = 1
        else:
            cost = 0
        if isinstance(value, (list, tuple)):
            return sum(cls._hir_cost(item) for item in value)
        if not is_dataclass(value):
            return cost
        return cost + sum(
            cls._hir_cost(getattr(value, field.name)) for field in fields(value)
        )

    @classmethod
    def _guarantees_exit(cls, statements: list[HIRStatement]) -> bool:
        if not statements:
            return False
        statement = statements[-1]
        if isinstance(statement, (HIRReturn, HIRRaise, HIRRethrow)):
            return True
        if isinstance(statement, (HIRBlock, HIRSequence)):
            return cls._guarantees_exit(statement.body)
        if isinstance(statement, HIRIf):
            return (
                statement.else_body is not None
                and all(cls._guarantees_exit(branch.body) for branch in statement.branches)
                and cls._guarantees_exit(statement.else_body)
            )
        return False

    def _current_declaration(self) -> HIRFunctionDeclaration | None:
        if self._b.inline_frames:
            return self._b.inline_frames[-1].declaration
        return self._b.declaration

    def _returns_errors(self, name: str, raises) -> bool:
        """Whether a function returns the error envelope: it raises, or a fatal
        error can leave it (D22)."""
        return bool(raises) or name in self.fatal_crossings

    def _function_return_type(
        self, declaration: HIRFunctionDeclaration, name: str | None = None
    ) -> str:
        """`name` is the symbol name, which for a method includes its owner."""
        value_type = self._type(declaration.return_type)
        if not self._returns_errors(name or declaration.name, declaration.raises):
            return value_type
        payload = self._payload_type(error.name for error in declaration.raises)
        key = (value_type, payload.type_name)
        name = self.result_types.get(key)
        if name is None:
            name = f'%jack.result.{len(self.result_types)}'
            fields = f'i1, i32, {payload.type_name}'
            if value_type != 'void':
                fields += f', {value_type}'
            self.module.type_definitions.append(f'{name} = type {{ {fields} }}')
            self.result_types[key] = name
        return name

    def _function_call_return_type(self, call: HIRCallExpression) -> str:
        declaration = HIRFunctionDeclaration(
            name=call.target.name, parameters=call.target.parameters, body=[],
            return_type=call.target.return_type, raises=call.target.raises,
        )
        return self._function_return_type(declaration)

    def _function_parameter_types(self, declaration, owner):
        values = []
        if declaration.self_parameter is not None:
            values.append(self._parameter_type(declaration.self_parameter.type_ref))
        values.extend(self._parameter_type(parameter.type_ref) for parameter in declaration.parameters)
        return values

    def _parameter_type(self, type_ref: TypeReference) -> str:
        return self._type(type_ref)

    def _function_name(self, declaration, owner):
        return f'{owner}.{declaration.name}' if owner is not None else declaration.name

    def _type(self, type_ref: TypeReference) -> str:
        if type_ref.pointer_mode is not None:
            return 'ptr'
        if type_ref.borrow is not None:
            if type_ref.name in self.views:
                return self._named_type(type_ref.name)
            if self._is_slice(type_ref):
                return self._slice_type(type_ref)
            return 'ptr'
        if type_ref.array_size is not None:
            return f'[{int(type_ref.array_size)} x {self._type(self._element_type(type_ref))}]'
        if self._is_slice(type_ref):
            return self._slice_type(type_ref)
        name = type_ref.name
        if name == 'void':
            return 'void'
        if name == 'str':
            return '%jack.str'
        if name in BUILTIN_TYPE_SPECS:
            spec = BUILTIN_TYPE_SPECS[name]
            if spec.family == 'float':
                return 'float' if spec.bits == 32 else 'double'
            return f'i{spec.bits}'
        declaration = self.types.get(name)
        if declaration is not None and getattr(declaration, 'language_item', None) == 'MaybeUninit':
            if declaration.language_item_type is None:
                raise LLVMLoweringError('MaybeUninit declaration has no element type.')
            return self._type(declaration.language_item_type)
        if name in self.types or name in self.views:
            return self._named_type(name)
        if name in {'c_void', 'c_char'}:
            return 'i8'
        return 'ptr'

    def _debug_type(self, type_ref: TypeReference) -> str:
        key = self._debug_type_key(type_ref)
        if key in self.module.debug_types:
            return key
        self.module.debug_types[key] = LLVMDebugType(
            key, type_ref.name, 'unspecified'
        )

        if self._is_slice(type_ref):
            element = self._element_type(type_ref)
            element_key = self._debug_type(element)
            pointer_key = self._debug_pointer_type(element_key)
            length_key = self._debug_type(TypeReference('usize'))
            members = (
                LLVMDebugMember('data', pointer_key, 0),
                LLVMDebugMember('length', length_key, 64),
            )
            self.module.debug_types[key] = LLVMDebugType(
                key, f'{element.name}[]', 'struct', 128, 64, members=members
            )
            return key

        if type_ref.borrow is not None:
            base = TypeReference(
                type_ref.name,
                list(type_ref.arguments),
                array_size=type_ref.array_size,
                is_slice=type_ref.is_slice,
            )
            base_key = self._debug_type(base)
            self.module.debug_types[key] = LLVMDebugType(
                key, f'&{type_ref.borrow} {base.name}', 'pointer', 64, 64,
                base_key=base_key,
            )
            return key

        if type_ref.array_size is not None:
            element_key = self._debug_type(self._element_type(type_ref))
            element = self.module.debug_types[element_key]
            count = int(type_ref.array_size)
            stride = self._align_to(element.size_bits, element.align_bits)
            self.module.debug_types[key] = LLVMDebugType(
                key, f'{type_ref.name}[{count}]', 'array', stride * count,
                element.align_bits, base_key=element_key, count=count,
            )
            return key

        if type_ref.name == 'str':
            byte_key = self._debug_type(TypeReference('u8'))
            pointer_key = self._debug_pointer_type(byte_key)
            length_key = self._debug_type(TypeReference('usize'))
            self.module.debug_types[key] = LLVMDebugType(
                key, 'str', 'struct', 128, 64,
                members=(
                    LLVMDebugMember('data', pointer_key, 0),
                    LLVMDebugMember('length', length_key, 64),
                ),
            )
            return key

        spec = BUILTIN_TYPE_SPECS.get(type_ref.name)
        if spec is not None:
            encoding = {
                'signed': 'DW_ATE_signed',
                'endian_signed': 'DW_ATE_signed',
                'unsigned': 'DW_ATE_unsigned',
                'raw': 'DW_ATE_unsigned',
                'float': 'DW_ATE_float',
                'bool': 'DW_ATE_boolean',
            }[spec.family]
            alignment = 8 if spec.bits < 8 else min(spec.bits, 64)
            self.module.debug_types[key] = LLVMDebugType(
                key, type_ref.name, 'basic', spec.bits, alignment,
                encoding=encoding,
            )
            return key

        declaration = self.types.get(type_ref.name)
        if declaration is not None:
            if getattr(declaration, 'language_item', None) == 'MaybeUninit':
                if declaration.language_item_type is None:
                    raise LLVMLoweringError('MaybeUninit declaration has no element type.')
                element_key = self._debug_type(declaration.language_item_type)
                element = self.module.debug_types[element_key]
                self.module.debug_types[key] = LLVMDebugType(
                    key,
                    f'MaybeUninit({element.name})',
                    element.kind,
                    element.size_bits,
                    element.align_bits,
                    encoding=element.encoding,
                    base_key=element.base_key,
                    count=element.count,
                    members=element.members,
                )
                return key
            if isinstance(declaration, HIREnumDeclaration):
                tag_key = self._debug_type(TypeReference('u32'))
                size, alignment = self._abi_size_align(type_ref)
                self.module.debug_types[key] = LLVMDebugType(
                    key,
                    declaration.source_name or declaration.name,
                    'struct',
                    size * 8,
                    alignment * 8,
                    members=(LLVMDebugMember('tag', tag_key, 0),),
                )
                return key
            fields = [
                (field.source_name or field.name, self._debug_type(field.type_ref))
                for field in declaration.fields
            ]
            size, alignment, members = self._debug_struct_layout(fields)
            self.module.debug_types[key] = LLVMDebugType(
                key, declaration.source_name or declaration.name, 'struct',
                size, alignment, members=members,
            )
            return key

        view = self.views.get(type_ref.name)
        if view is not None:
            fields = []
            for field in view.fields:
                if self._is_slice(field.type_ref):
                    field_key = self._debug_type(field.type_ref)
                else:
                    base_key = self._debug_type(TypeReference(
                        field.type_ref.name,
                        list(field.type_ref.arguments),
                        array_size=field.type_ref.array_size,
                        is_slice=field.type_ref.is_slice,
                    ))
                    field_key = self._debug_pointer_type(base_key)
                fields.append((field.name, field_key))
            size, alignment, members = self._debug_struct_layout(fields)
            self.module.debug_types[key] = LLVMDebugType(
                key, view.source_name or view.name, 'struct', size, alignment,
                members=members,
            )
            return key

        self.module.debug_types[key] = LLVMDebugType(
            key, type_ref.name, 'unspecified'
        )
        return key

    def _debug_pointer_type(self, base_key: str) -> str:
        key = f'ptr:{base_key}'
        if key not in self.module.debug_types:
            name = self.module.debug_types[base_key].name
            self.module.debug_types[key] = LLVMDebugType(
                key, f'&{name}', 'pointer', 64, 64, base_key=base_key
            )
        return key

    def _debug_struct_layout(
        self, fields: list[tuple[str, str]]
    ) -> tuple[int, int, tuple[LLVMDebugMember, ...]]:
        if not fields:
            return 8, 8, ()
        offset = 0
        alignment = 8
        members = []
        for name, type_key in fields:
            descriptor = self.module.debug_types[type_key]
            field_alignment = max(descriptor.align_bits, 8)
            offset = self._align_to(offset, field_alignment)
            members.append(LLVMDebugMember(name, type_key, offset))
            offset += max(descriptor.size_bits, 8)
            alignment = max(alignment, field_alignment)
        return self._align_to(offset, alignment), alignment, tuple(members)

    @staticmethod
    def _align_to(value: int, alignment: int) -> int:
        return ((value + alignment - 1) // alignment) * alignment

    @staticmethod
    def _debug_type_key(type_ref: TypeReference) -> str:
        suffix = ''
        if type_ref.array_size is not None:
            suffix += f'[{int(type_ref.array_size)}]'
        if type_ref.is_slice:
            suffix += '[]'
        if type_ref.borrow is not None:
            suffix += f'&{type_ref.borrow}'
        return f'{type_ref.name}{suffix}'

    def _slice_type(self, type_ref: TypeReference) -> str:
        key = self._type(self._element_type(type_ref)).replace(' ', '').replace('%', '').replace('"', '')
        name = f'%jack.slice.{key}'
        definition = f'{name} = type {{ ptr, i64 }}'
        if definition not in self.module.type_definitions:
            self.module.type_definitions.append(definition)
        return name

    def _view_field_type(self, type_ref):
        return self._type(type_ref) if self._is_slice(type_ref) else 'ptr'

    def _element_type(self, type_ref: TypeReference) -> TypeReference:
        return TypeReference(type_ref.name, list(type_ref.arguments))

    def _is_slice(self, type_ref):
        return bool(type_ref.is_slice)

    def _named_type(self, name):
        return f'%{quoted(name)}'

    def _global_name(self, name):
        return f'@{quoted(name)}'

    def _string(self, data: bytes) -> str:
        existing = self.string_globals.get(data)
        if existing is not None:
            return existing
        name = f'@.str.{len(self.string_globals)}'
        escaped = ''.join(chr(byte) if 32 <= byte < 127 and byte not in {34, 92} else f'\\{byte:02X}' for byte in data) + '\\00'
        self.module.globals.append(f'{name} = private unnamed_addr constant [{len(data) + 1} x i8] c"{escaped}"')
        self.string_globals[data] = name
        return name

    def _cstring_pointer(self, text):
        data = text.encode('utf-8')
        name = self._string(data)
        return f'getelementptr inbounds ([{len(data) + 1} x i8], ptr {name}, i32 0, i32 0)'

    def _as_i32(self, operand: str) -> str:
        if operand.lstrip('-').isdigit() and -(1 << 31) <= int(operand) < (1 << 31):
            return operand
        value = self._b.temp('i32')
        self._b.emit(f'{value} = trunc i64 {operand} to i32')
        return value

    def _integer_as_i64(self, value: LLVMValue) -> str:
        if value.type_name == 'i64':
            return value.operand
        if value.operand.lstrip('-').isdigit():
            return value.operand
        result = self._b.temp('index')
        spec = BUILTIN_TYPE_SPECS.get(value.type_ref.name)
        operation = (
            'sext'
            if spec is not None and spec.family in {'signed', 'endian_signed'}
            else 'zext'
        )
        self._b.emit(f'{result} = {operation} {value.type_name} {value.operand} to i64')
        return result

    def _expression_label(self, expression):
        if isinstance(expression, HIRVariableExpression):
            return expression.name
        if isinstance(expression, HIRFieldAccessExpression):
            return f'{self._expression_label(expression.target)}.{expression.field_name}'
        if isinstance(expression, HIRCallExpression):
            return f'{expression.target.name}()'
        return ''

    @property
    def _b(self) -> FunctionBuilder:
        if self.builder is None:
            raise LLVMLoweringError('LLVM instruction emitted outside a function.')
        return self.builder


def lower_to_llvm(
    program: HIRProgram, *, debug: bool = False, optimization: int = 0
) -> LLVMModule:
    return LLVMLoweringPass(
        debug=debug, optimization=optimization
    ).lower(program)
