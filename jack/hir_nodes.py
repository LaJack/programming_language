from __future__ import annotations

from dataclasses import dataclass, field
from typing import Literal

try:
    from .source_model import SourceSpan, TypeReference
except ImportError:
    from source_model import SourceSpan, TypeReference


HIRCallKind = Literal['function', 'method', 'len', 'builtin_conversion']


@dataclass(frozen=True, kw_only=True)
class HIRNode:
    span: SourceSpan | None = field(default=None, compare=False)


@dataclass(frozen=True, kw_only=True)
class HIRProgram(HIRNode):
    declarations: list[HIRDeclaration] = field(default_factory=list)
    body: list[HIRStatement] = field(default_factory=list)
    top_level: list[HIRStatement] = field(default_factory=list)
    entry_module: str | None = None
    entry_function_name: str | None = None
    module_dependencies: dict[str | None, list[str]] = field(default_factory=dict)
    # The functions a fatal error can leave (D22): those where an error
    # becomes fatal and their callers. They keep the error return convention.
    fatal_crossings: frozenset[str] = frozenset()
    # Whether a fatal error can leave the top-level code.
    body_fatal: bool = False


@dataclass(frozen=True, kw_only=True)
class HIRVariableSymbol(HIRNode):
    name: str
    type_ref: TypeReference
    comptime: bool = False
    public: bool = False
    module_name: str | None = None
    source_name: str | None = None
    extern: bool = False
    abi: str | None = None
    synthetic: bool = False
    constant: bool = False

    @property
    def type(self) -> TypeReference:
        return self.type_ref


@dataclass(frozen=True, kw_only=True)
class HIRViewFieldSymbol(HIRNode):
    name: str
    type_ref: TypeReference
    mode: str

    @property
    def type(self) -> TypeReference:
        return self.type_ref


@dataclass(frozen=True, kw_only=True)
class HIRStatement(HIRNode):
    module_name: str | None = field(default=None, compare=False)
    source_name: str | None = field(default=None, compare=False)


@dataclass(frozen=True, kw_only=True)
class HIRDeclaration(HIRStatement):
    pass


@dataclass(frozen=True, kw_only=True)
class HIRBlock(HIRStatement):
    body: list[HIRStatement] = field(default_factory=list)


@dataclass(frozen=True, kw_only=True)
class HIRSequence(HIRStatement):
    """Ordered statements that do not introduce a lexical scope."""

    body: list[HIRStatement] = field(default_factory=list)


@dataclass(frozen=True, kw_only=True)
class HIRModuleDeclaration(HIRDeclaration):
    name: str


@dataclass(frozen=True, kw_only=True)
class HIRImportDeclaration(HIRDeclaration):
    module_name: str
    alias: str | None = None
    symbols: list[str] | None = None


@dataclass(frozen=True, kw_only=True)
class HIRTypeDeclaration(HIRDeclaration):
    name: str
    fields: list[HIRVariableSymbol]
    methods: list[HIRFunctionDeclaration] = field(default_factory=list)
    public: bool = False
    module_name: str | None = None
    source_name: str | None = None
    extern: bool = False
    abi: str | None = None
    language_item: str | None = None
    language_item_type: TypeReference | None = None

    @property
    def parameters(self) -> list[HIRVariableSymbol]:
        return []


@dataclass(frozen=True, kw_only=True)
class HIREnumVariant(HIRNode):
    name: str
    discriminant: int
    fields: list[HIRVariableSymbol] = field(default_factory=list)


@dataclass(frozen=True, kw_only=True)
class HIREnumDeclaration(HIRDeclaration):
    name: str
    variants: list[HIREnumVariant]
    methods: list[HIRFunctionDeclaration] = field(default_factory=list)
    public: bool = False
    module_name: str | None = None
    source_name: str | None = None

    @property
    def parameters(self) -> list[HIRVariableSymbol]:
        return []


@dataclass(frozen=True, kw_only=True)
class HIRViewDeclaration(HIRDeclaration):
    name: str
    fields: list[HIRViewFieldSymbol]
    public: bool = False
    module_name: str | None = None
    source_name: str | None = None


@dataclass(frozen=True, kw_only=True)
class HIRFunctionDeclaration(HIRDeclaration):
    name: str
    parameters: list[HIRVariableSymbol]
    body: list[HIRStatement]
    return_type: TypeReference
    self_parameter: HIRVariableSymbol | None = None
    raises: list[TypeReference] = field(default_factory=list)
    raises_inferred: bool = False
    public: bool = False
    module_name: str | None = None
    source_name: str | None = None
    extern: bool = False
    abi: str | None = None
    interface_name: str | None = None
    synthetic: bool = False
    unsafe: bool = False


@dataclass(frozen=True, kw_only=True)
class HIRGlobalVariable(HIRDeclaration):
    symbol: HIRVariableSymbol
    initializer: HIRExpression | None = None
    constructor_call: HIRCallExpression | None = None


@dataclass(frozen=True, kw_only=True)
class HIRExpression(HIRNode):
    type_ref: TypeReference
    read_type: TypeReference | None


@dataclass(frozen=True, kw_only=True)
class HIRLiteralExpression(HIRExpression):
    value: object
    literal_type: str


@dataclass(frozen=True, kw_only=True)
class HIRVariableExpression(HIRExpression):
    name: str


@dataclass(frozen=True, kw_only=True)
class HIRFieldAccessExpression(HIRExpression):
    target: HIRExpression
    field_name: str
    owner_type_name: str
    from_view: bool = False


@dataclass(frozen=True, kw_only=True)
class HIRBorrowExpression(HIRExpression):
    mode: str
    expr: HIRExpression


@dataclass(frozen=True, kw_only=True)
class HIRDereferenceExpression(HIRExpression):
    expr: HIRExpression


@dataclass(frozen=True, kw_only=True)
class HIRRawAddressExpression(HIRExpression):
    mode: str
    expr: HIRExpression


@dataclass(frozen=True, kw_only=True)
class HIRPointerOffsetExpression(HIRExpression):
    pointer: HIRExpression
    offset: HIRExpression


@dataclass(frozen=True, kw_only=True)
class HIRPointerCastExpression(HIRExpression):
    pointer: HIRExpression


@dataclass(frozen=True, kw_only=True)
class HIRMaybeUninitWriteExpression(HIRExpression):
    slot: HIRExpression
    value: HIRExpression


@dataclass(frozen=True, kw_only=True)
class HIRMaybeUninitTakeExpression(HIRExpression):
    slot: HIRExpression


@dataclass(frozen=True, kw_only=True)
class HIRMaybeUninitBorrowExpression(HIRExpression):
    slot: HIRExpression
    mode: str


@dataclass(frozen=True, kw_only=True)
class HIRIndexExpression(HIRExpression):
    target: HIRExpression
    index: HIRExpression


@dataclass(frozen=True, kw_only=True)
class HIRSliceExpression(HIRExpression):
    target: HIRExpression
    start: HIRExpression | None = None
    end: HIRExpression | None = None


@dataclass(frozen=True, kw_only=True)
class HIRInitializedSliceExpression(HIRExpression):
    pointer: HIRExpression
    length: HIRExpression


@dataclass(frozen=True, kw_only=True)
class HIRCompositeExpression(HIRExpression):
    left: HIRExpression
    operator: str
    right: HIRExpression


@dataclass(frozen=True, kw_only=True)
class HIRUnaryExpression(HIRExpression):
    operator: str
    expr: HIRExpression


@dataclass(frozen=True, kw_only=True)
class HIRFormattedStringExpression(HIRExpression):
    parts: list[str | HIRExpression]


@dataclass(frozen=True, kw_only=True)
class HIRStructLiteralField(HIRNode):
    name: str
    expr: HIRExpression


@dataclass(frozen=True, kw_only=True)
class HIRStructLiteralExpression(HIRExpression):
    fields: list[HIRStructLiteralField]


@dataclass(frozen=True, kw_only=True)
class HIRArrayLiteralExpression(HIRExpression):
    elements: list[HIRExpression]


@dataclass(frozen=True, kw_only=True)
class HIRArrayRepeatExpression(HIRExpression):
    """One trivially copied value, evaluated once, stored in every element."""
    value: HIRExpression
    count: int


@dataclass(frozen=True, kw_only=True)
class HIREnumConstructExpression(HIRExpression):
    enum_name: str
    variant_name: str
    discriminant: int
    arguments: list[HIRExpression] = field(default_factory=list)


@dataclass(frozen=True, kw_only=True)
class HIRCallTarget:
    kind: HIRCallKind
    name: str
    return_type: TypeReference
    parameters: list[HIRVariableSymbol] = field(default_factory=list)
    self_parameter: HIRVariableSymbol | None = None
    raises: list[TypeReference] = field(default_factory=list)
    extern: bool = False
    abi: str | None = None
    owner_type_name: str | None = None
    receiver_name: str | None = None


@dataclass(frozen=True, kw_only=True)
class HIRCallExpression(HIRExpression):
    target: HIRCallTarget
    arguments: list[HIRExpression]
    receiver: HIRExpression | None = None
    implicit_self_argument: HIRBorrowExpression | None = None
    # The errors that become fatal if the call raises them, and where (D22).
    fatal_errors: tuple[str, ...] = ()
    fatal_site: str | None = None


@dataclass(frozen=True, kw_only=True)
class HIRVariableDeclaration(HIRStatement):
    symbol: HIRVariableSymbol
    initializer: HIRExpression | None = None
    constructor_call: HIRCallExpression | None = None
    initialized: bool = True


@dataclass(frozen=True, kw_only=True)
class HIRAssignment(HIRStatement):
    target: HIRExpression
    expr: HIRExpression
    target_type: TypeReference


@dataclass(frozen=True, kw_only=True)
class HIRExpressionStatement(HIRStatement):
    expr: HIRExpression


@dataclass(frozen=True, kw_only=True)
class HIRReturn(HIRStatement):
    expr: HIRExpression | None = None


@dataclass(frozen=True, kw_only=True)
class HIRRaise(HIRStatement):
    expr: HIRExpression
    error_type: TypeReference
    # Set where the raised error becomes fatal (D22).
    fatal_site: str | None = None


@dataclass(frozen=True, kw_only=True)
class HIRRethrow(HIRStatement):
    # The errors that become fatal if rethrown, and where (D22).
    fatal_errors: tuple[str, ...] = ()
    fatal_site: str | None = None


@dataclass(frozen=True, kw_only=True)
class HIRPrint(HIRStatement):
    expr: HIRExpression
    label: str | None = None


@dataclass(frozen=True, kw_only=True)
class HIRIfBranch(HIRNode):
    condition: HIRExpression
    body: list[HIRStatement]


@dataclass(frozen=True, kw_only=True)
class HIRIf(HIRStatement):
    branches: list[HIRIfBranch]
    else_body: list[HIRStatement] | None = None


@dataclass(frozen=True, kw_only=True)
class HIRMatchBinding(HIRNode):
    symbol: HIRVariableSymbol | None
    field_index: int


@dataclass(frozen=True, kw_only=True)
class HIRMatchArm(HIRNode):
    variant_name: str | None
    discriminant: int | None
    bindings: list[HIRMatchBinding] = field(default_factory=list)
    body: list[HIRStatement] | None = None
    expression: HIRExpression | None = None


@dataclass(frozen=True, kw_only=True)
class HIRMatch(HIRStatement, HIRExpression):
    scrutinee: HIRExpression
    ownership: str
    arms: list[HIRMatchArm]


@dataclass(frozen=True, kw_only=True)
class HIRWhile(HIRStatement):
    condition: HIRExpression
    body: list[HIRStatement]
    condition_setup: list[HIRStatement] = field(default_factory=list)


@dataclass(frozen=True, kw_only=True)
class HIRFor(HIRStatement):
    initializer: HIRStatement | None = None
    condition: HIRExpression | None = None
    condition_setup: list[HIRStatement] = field(default_factory=list)
    update: HIRStatement | None = None
    body: list[HIRStatement] = field(default_factory=list)


@dataclass(frozen=True, kw_only=True)
class HIRCatchClause(HIRNode):
    # Empty catches every error an earlier handler of the `try` does not.
    error_types: list[TypeReference]
    name: str | None
    body: list[HIRStatement]
    # A catch-all that cleanup lowering adds to run cleanups and rethrow; it
    # also receives fatal errors, which no handler in the source catches.
    cleanup: bool = False


@dataclass(frozen=True, kw_only=True)
class HIRCatchArm(HIRNode):
    # Empty catches every error an earlier arm does not.
    error_types: list[TypeReference]
    name: str | None
    # Statements run before `value`, or the ones that leave with `raise` or
    # `return` when there is no value.
    body: list[HIRStatement]
    value: HIRExpression | None = None


@dataclass(frozen=True, kw_only=True)
class HIRCatchExpression(HIRExpression):
    """The call's value, or the fallback of the arm that handles an error
    raised while `call_prelude` and `call` are evaluated (D22)."""
    call_prelude: list[HIRStatement]
    call: HIRExpression
    arms: list[HIRCatchArm]


@dataclass(frozen=True, kw_only=True)
class HIRTry(HIRStatement):
    body: list[HIRStatement]
    catches: list[HIRCatchClause]


@dataclass(frozen=True, kw_only=True)
class HIRErrorCleanup(HIRStatement):
    """Runs `body`; if it raises any error, runs `cleanup` and propagates that error.

    Produced only by native cleanup lowering. `cleanup` runs the deferred
    statements an error exit owes; it cannot raise, rethrow, or return, so one
    copy serves every error the body raises.
    """

    body: list[HIRStatement]
    cleanup: list[HIRStatement]


@dataclass(frozen=True, kw_only=True)
class HIRDefer(HIRStatement):
    """A statement run when the enclosing block exits; `on_error` runs it only on a raised error.

    Cleanup lowering replaces it with a copy at each exit of the block.
    """
    body: list[HIRStatement]
    on_error: bool = False


@dataclass(frozen=True, kw_only=True)
class HIRUnsafeBlock(HIRStatement):
    body: list[HIRStatement]
