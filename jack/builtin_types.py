from dataclasses import dataclass
import struct
import sys


@dataclass(frozen=True)
class BuiltinTypeSpec:
    name: str
    family: str
    bits: int
    c_type: str
    printf_macro: str | None = None
    printf_width: int | None = None
    endian: str | None = None


SIGNED_INTEGER_TYPES = {'i64', 'i32', 'i16', 'i8'}
UNSIGNED_INTEGER_TYPES = {'usize', 'u64', 'u32', 'u16', 'u8'}
ENDIAN_INTEGER_TYPES = {'be_i32', 'le_i32'}
RAW_BYTE_TYPES = {'b64', 'b32', 'b16', 'b8'}
FLOAT_TYPES = {'f64', 'f32'}
BOOL_TYPES = {'bool'}
NUMERIC_TYPES = SIGNED_INTEGER_TYPES | UNSIGNED_INTEGER_TYPES | ENDIAN_INTEGER_TYPES | FLOAT_TYPES
INTEGER_TYPES = SIGNED_INTEGER_TYPES | UNSIGNED_INTEGER_TYPES | ENDIAN_INTEGER_TYPES


BUILTIN_TYPE_SPECS: dict[str, BuiltinTypeSpec] = {
    'i64': BuiltinTypeSpec('i64', 'signed', 64, 'int64_t', 'PRId64'),
    'i32': BuiltinTypeSpec('i32', 'signed', 32, 'int32_t', 'PRId32'),
    'i16': BuiltinTypeSpec('i16', 'signed', 16, 'int16_t', 'PRId16'),
    'i8': BuiltinTypeSpec('i8', 'signed', 8, 'int8_t', 'PRId8'),
    'be_i32': BuiltinTypeSpec('be_i32', 'endian_signed', 32, 'int32_t', 'PRId32', endian='big'),
    'le_i32': BuiltinTypeSpec('le_i32', 'endian_signed', 32, 'int32_t', 'PRId32', endian='little'),
    'usize': BuiltinTypeSpec('usize', 'unsigned', sys.maxsize.bit_length() + 1, 'size_t', 'zu'),
    'u64': BuiltinTypeSpec('u64', 'unsigned', 64, 'uint64_t', 'PRIu64'),
    'u32': BuiltinTypeSpec('u32', 'unsigned', 32, 'uint32_t', 'PRIu32'),
    'u16': BuiltinTypeSpec('u16', 'unsigned', 16, 'uint16_t', 'PRIu16'),
    'u8': BuiltinTypeSpec('u8', 'unsigned', 8, 'uint8_t', 'PRIu8'),
    'b64': BuiltinTypeSpec('b64', 'raw', 64, 'uint64_t', 'PRIx64', 16),
    'b32': BuiltinTypeSpec('b32', 'raw', 32, 'uint32_t', 'PRIx32', 8),
    'b16': BuiltinTypeSpec('b16', 'raw', 16, 'uint16_t', 'PRIx16', 4),
    'b8': BuiltinTypeSpec('b8', 'raw', 8, 'uint8_t', 'PRIx8', 2),
    'f64': BuiltinTypeSpec('f64', 'float', 64, 'double'),
    'f32': BuiltinTypeSpec('f32', 'float', 32, 'float'),
    'bool': BuiltinTypeSpec('bool', 'bool', 1, 'bool'),
}


def is_builtin_type(type_name: str) -> bool:
    return type_name in BUILTIN_TYPE_SPECS


def is_numeric_type(type_name: str) -> bool:
    return type_name in NUMERIC_TYPES


def is_integer_type(type_name: str) -> bool:
    return type_name in INTEGER_TYPES


def is_bitwise_type(type_name: str) -> bool:
    return type_name in INTEGER_TYPES or type_name in RAW_BYTE_TYPES


def is_negatable_type(type_name: str) -> bool:
    spec = BUILTIN_TYPE_SPECS.get(type_name)
    return spec is not None and spec.family in {'signed', 'endian_signed', 'float'}


def wrap_integer(value: int, type_name: str) -> int:
    """Reduce `value` to the range of an integer or raw byte type, as two's complement does."""
    spec = BUILTIN_TYPE_SPECS[type_name]
    value &= (1 << spec.bits) - 1
    if spec.family in {'signed', 'endian_signed'} and value >= 1 << (spec.bits - 1):
        value -= 1 << spec.bits
    return value


def divide_integers(operator: str, left: int, right: int, type_name: str) -> int:
    """Integer `/` or `%`, rounding toward zero as the hardware does; Python's // floors.

    The remainder takes the sign of the dividend. Division by zero and MIN / -1
    or MIN % -1 are undefined behavior, reported as ArithmeticError.
    """
    if right == 0:
        raise ZeroDivisionError('integer division by zero')
    spec = BUILTIN_TYPE_SPECS[type_name]
    if spec.family in {'signed', 'endian_signed'} and right == -1 and left == -(1 << (spec.bits - 1)):
        raise ArithmeticError(f'{type_name} {operator} -1 overflows for the minimum value')
    quotient = abs(left) // abs(right)
    if (left < 0) != (right < 0):
        quotient = -quotient
    return quotient if operator == '/' else left - right * quotient


def bitwise_value(
    operator: str, left: int, type_name: str, right: int | None = None
) -> int:
    spec = BUILTIN_TYPE_SPECS[type_name]
    bits = spec.bits
    mask = (1 << bits) - 1
    unsigned_left = left & mask
    if operator == '~':
        result = (~unsigned_left) & mask
    elif operator in {'&', '|', '^'}:
        if right is None:
            raise ValueError(f'Operator {operator} requires a right operand.')
        unsigned_right = right & mask
        result = {
            '&': unsigned_left & unsigned_right,
            '|': unsigned_left | unsigned_right,
            '^': unsigned_left ^ unsigned_right,
        }[operator]
    elif operator in {'<<', '>>'}:
        if right is None or right < 0:
            raise ValueError('Shift count must be unsigned.')
        if right >= bits:
            return 0
        if operator == '<<':
            result = (unsigned_left << right) & mask
        elif spec.family in {'signed', 'endian_signed'}:
            return left >> right
        else:
            result = unsigned_left >> right
    else:
        raise ValueError(f'Unknown bitwise operator {operator}.')
    if spec.family in {'signed', 'endian_signed'} and result >= (1 << (bits - 1)):
        return result - (1 << bits)
    return result


def is_raw_byte_type(type_name: str) -> bool:
    return type_name in RAW_BYTE_TYPES


def is_endian_integer_type(type_name: str) -> bool:
    return type_name in ENDIAN_INTEGER_TYPES


def is_float_type(type_name: str) -> bool:
    return type_name in FLOAT_TYPES


def is_bool_type(type_name: str) -> bool:
    return type_name in BOOL_TYPES


def builtin_conversion_allowed(source_type: str | None, target_type: str) -> bool:
    target = BUILTIN_TYPE_SPECS[target_type]
    if source_type is None:
        return True

    source = BUILTIN_TYPE_SPECS[source_type]
    if target.family == 'bool' or source.family == 'bool':
        return target.family == source.family == 'bool'
    integer_families = {'signed', 'unsigned', 'endian_signed'}
    if target.family == 'float':
        return source.family in {*integer_families, 'float'}
    if target.family in integer_families:
        return source.family in integer_families
    if target.family == 'raw':
        return source.family in {*integer_families, 'raw'}
    return False


# usize is at least 32 and at most 64 bits wide on every target.
_USIZE_MIN_BITS = 32
_USIZE_MAX_BITS = 64


def implicit_conversion_allowed(source_type: str, target_type: str) -> bool:
    """Whether a value converts without an explicit conversion (D20).

    Only conversions that never lose a value are implicit: widening within a
    signedness, unsigned to a wider signed type, and integer to float when every
    value is exact. Endian-explicit and raw byte types never convert implicitly.
    """
    if source_type == target_type:
        return True
    source = BUILTIN_TYPE_SPECS[source_type]
    target = BUILTIN_TYPE_SPECS[target_type]

    def widest(name: str, spec: BuiltinTypeSpec) -> int:
        return _USIZE_MAX_BITS if name == 'usize' else spec.bits

    def narrowest(name: str, spec: BuiltinTypeSpec) -> int:
        return _USIZE_MIN_BITS if name == 'usize' else spec.bits

    if source.family == 'signed' and target.family == 'signed':
        return target.bits > source.bits
    if source.family == 'unsigned' and target.family == 'unsigned':
        return narrowest(target_type, target) >= widest(source_type, source)
    if source.family == 'unsigned' and target.family == 'signed':
        return target.bits > widest(source_type, source)
    if source.family == 'float' and target.family == 'float':
        return target.bits > source.bits
    if source.family in {'signed', 'unsigned'} and target.family == 'float':
        mantissa = 24 if target_type == 'f32' else 53
        return widest(source_type, source) <= mantissa
    return False


def adapted_literal_type(
    operator: str, literal_type: str, other_type: str, literal_is_right: bool
) -> str | None:
    """The type a numeric literal operand takes from the other operand (D20).

    The caller checks that the literal's value fits. A literal shift count is a u32.
    """
    if operator in {'&&', '||'} or literal_type not in {'i32', 'f64'}:
        return None
    if operator in {'<<', '>>'}:
        return 'u32' if literal_is_right and literal_type == 'i32' else None
    other = BUILTIN_TYPE_SPECS.get(other_type)
    if other is None or other_type == literal_type:
        return None
    if literal_type == 'i32' and other.family in {'signed', 'unsigned', 'endian_signed', 'raw', 'float'}:
        return other_type
    if literal_type == 'f64' and other.family == 'float':
        return other_type
    return None


def cast_builtin_value(
    value: object,
    type_name: str,
    source_type: str | None = None,
    memory_raw: bool = False,
    truncate: bool = False,
) -> object:
    """Convert `value` to a builtin type.

    An implicit conversion requires the value to fit. An explicit one
    (`truncate`) wraps integers to the target's range, as native code does.
    """
    spec = BUILTIN_TYPE_SPECS[type_name]
    if isinstance(value, JackPrimitiveValue):
        source_type = value.type_name
        value = value.value

    if source_type is not None and not builtin_conversion_allowed(source_type, type_name):
        raise TypeError(f'Cannot convert {source_type} to {type_name}.')

    if spec.family == 'bool':
        if type(value) is not bool:
            raise TypeError(f'Cannot convert {value!r} to bool.')
        return value

    if type(value) is bool:
        raise TypeError(f'Cannot convert bool to {type_name}.')

    if spec.family == 'float':
        converted = float(value)
        if type_name == 'f32':
            converted = struct.unpack('f', struct.pack('f', converted))[0]
        return converted

    if type(value) is float:
        raise TypeError(f'Cannot convert float to {type_name}.')

    source_spec = BUILTIN_TYPE_SPECS.get(source_type or '')
    if spec.family == 'raw' and memory_raw and source_spec is not None:
        if source_spec.family in {'signed', 'unsigned', 'endian_signed'} and source_spec.bits == spec.bits:
            return _memory_raw_integer_value(int(value), source_spec)

    converted = int(value)
    if truncate:
        return wrap_integer(converted, type_name)
    if spec.family in {'signed', 'endian_signed'}:
        lower = -(1 << (spec.bits - 1))
        upper = (1 << (spec.bits - 1)) - 1
    else:
        lower = 0
        upper = (1 << spec.bits) - 1
    if converted < lower or converted > upper:
        raise ValueError(f'{converted!r} is outside the range of {type_name}.')
    return converted


def _memory_raw_integer_value(value: int, source_spec: BuiltinTypeSpec) -> int:
    byte_count = source_spec.bits // 8
    endian = source_spec.endian or sys.byteorder
    signed = source_spec.family in {'signed', 'endian_signed'}
    data = value.to_bytes(byte_count, endian, signed=signed)
    return int.from_bytes(data, 'big', signed=False)


def default_builtin_value(type_name: str) -> object:
    if is_bool_type(type_name):
        return False
    if is_float_type(type_name):
        return 0.0
    return 0


def format_builtin_value(value: object, type_name: str) -> str:
    raw_value = value.value if isinstance(value, JackPrimitiveValue) else value
    if is_bool_type(type_name):
        return 'true' if raw_value else 'false'
    if is_raw_byte_type(type_name):
        spec = BUILTIN_TYPE_SPECS[type_name]
        return f'0x{int(raw_value):0{spec.printf_width}x}'
    if is_float_type(type_name):
        return f'{float(raw_value):g}'
    return str(int(raw_value))


class BuiltinType:
    def __init__(self, name: str) -> None:
        self.name = name

    def __call__(
        self,
        value: object | None = None,
        source_type: str | None = None,
        memory_raw: bool = False,
    ) -> 'JackPrimitiveValue':
        if value is None:
            value = default_builtin_value(self.name)
        return JackPrimitiveValue(
            self.name,
            # Runtime values: conversions and arithmetic results wrap.
            cast_builtin_value(
                value, self.name, source_type=source_type, memory_raw=memory_raw,
                truncate=True,
            ),
        )


@dataclass(frozen=True)
class JackPrimitiveValue:
    type_name: str
    value: object

    def __str__(self) -> str:
        return format_builtin_value(self, self.type_name)

    def __bool__(self) -> bool:
        return bool(self.value)

    def __eq__(self, other: object) -> bool:
        if isinstance(other, JackPrimitiveValue):
            return self.type_name == other.type_name and self.value == other.value
        return self.value == other

    def __int__(self) -> int:
        return int(self.value)

    def __float__(self) -> float:
        return float(self.value)


def runtime_builtin_types() -> dict[str, BuiltinType]:
    return {name: BuiltinType(name) for name in BUILTIN_TYPE_SPECS}
