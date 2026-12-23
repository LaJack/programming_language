//! The syntax tree. It stays close to the grammar: types and expressions
//! share their syntax, so expressions can hold type forms (`u8*`, `u8[]`,
//! `volatile Gpio*`) and name resolution decides later.

use crate::source::Span;

#[derive(Clone, Debug)]
pub struct Ident {
    pub name: String,
    pub span: Span,
}

/// A parsed file, or one module of a multi-module example.
#[derive(Clone, Debug)]
pub struct Module {
    pub items: Vec<Stmt>,
}

// ---------------------------------------------------------------- qualifiers

#[derive(Clone, Debug)]
pub enum Annotation {
    Padded,
    Align(Expr),
    ByteOrder(Ident),
    Region(Vec<u8>),
    Stack(Expr),
    Calls(Vec<Ident>),
    Keeps(Vec<Ident>),
    /// `interrupt(priority)`, or `interrupt(unmaskable)` when the expression is
    /// absent.
    Interrupt(Option<Expr>),
}

#[derive(Clone, Debug, Default)]
pub struct Qualifiers {
    pub public: bool,
    pub private: bool,
    pub mutable: bool,
    pub comptime: bool,
    pub runtime: bool,
    pub shared: bool,
    /// Provided by the compiler: in the standard library only.
    pub builtin: bool,
    /// `extern`, with its C symbol when given.
    pub external: Option<Option<Vec<u8>>>,
    /// `export`, with its C symbol when given.
    pub export: Option<Option<Vec<u8>>>,
    pub annotations: Vec<(Annotation, Span)>,
    pub span: Option<Span>,
}

impl Qualifiers {
    pub fn is_empty(&self) -> bool {
        self.span.is_none()
    }
}

// --------------------------------------------------------------------- types

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypeQualifier {
    In,
    Out,
    Inout,
    Volatile,
    Shared,
}

#[derive(Clone, Debug)]
pub struct Type {
    pub qualifiers: Vec<TypeQualifier>,
    pub base: TypeBase,
    pub suffixes: Vec<TypeSuffix>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum TypeBase {
    /// A name path, with comptime arguments: `u8`, `std.c.int`, `Vector(u8, 4)`.
    Named {
        path: Vec<Ident>,
        arguments: Option<Vec<Expr>>,
    },
    Void,
    Never,
    /// `type`, the type of types.
    Type,
    Function {
        returns: Box<Type>,
        parameters: Vec<Type>,
        /// The errors it fails with, when it can.
        fails: Option<Vec<Ident>>,
    },
    Paren(Box<Type>),
    /// `@name...` or `@(type)...` standing for a type.
    Description(Box<Expr>),
}

#[derive(Clone, Debug)]
pub enum TypeSuffix {
    Pointer,
    Slice,
    Array(Expr),
}

// --------------------------------------------------------------- expressions

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnaryOp {
    Negate,
    Not,
    BitNot,
    AddressOf,
    Deref,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinaryOp {
    Mul,
    Div,
    Rem,
    MulWrap,
    Add,
    Sub,
    AddWrap,
    SubWrap,
    Shl,
    Shr,
    BitAnd,
    BitXor,
    BitOr,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

#[derive(Clone, Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum ExprKind {
    Int(String),
    Float(String),
    Char(u8),
    Str(Vec<u8>),
    CStr(Vec<u8>),
    Format(Vec<FormatPiece>),
    Bool(bool),
    Undefined,
    /// `...`: code left out of an example.
    Elided,
    Name(String),
    /// `@name` or `@(argument)`.
    Describe(Box<Expr>),
    Member(Box<Expr>, Ident),
    /// `x.@(name)`.
    NamedMember(Box<Expr>, Box<Expr>),
    Call(Box<Expr>, Vec<Expr>),
    Index(Box<Expr>, Box<Expr>),
    Slice(Box<Expr>, Option<Box<Expr>>, Option<Box<Expr>>),
    /// `T[]`, a slice type.
    SliceType(Box<Expr>),
    /// `T*`, a pointer type.
    PointerType(Box<Expr>),
    /// `volatile Gpio*`, `in u8*`: qualifiers on a type in an expression.
    Qualified(Vec<TypeQualifier>, Box<Expr>),
    /// A type that only the type syntax can write, such as `fn void(u8)`.
    Type(Box<Type>),
    StructLiteral {
        ty: Box<Expr>,
        base: Option<Box<Expr>>,
        entries: Vec<Entry>,
        elided: bool,
    },
    ArrayLiteral(Vec<Expr>),
    Repeat(Box<Expr>, Box<Expr>),
    Unary(UnaryOp, Box<Expr>),
    Binary(BinaryOp, Box<Expr>, Box<Expr>),
    Try(Box<Expr>),
    Comptime(Box<Expr>),
    Catch {
        expr: Box<Expr>,
        binding: Option<Ident>,
        handler: Box<CatchHandler>,
    },
    If {
        condition: Box<Expr>,
        then: Box<Expr>,
        otherwise: Box<Expr>,
    },
    Match(Box<Match>),
    Paren(Box<Expr>),
}

#[derive(Clone, Debug)]
pub enum FormatPiece {
    Text(String),
    Placeholder { expr: Expr, options: Option<String> },
}

#[derive(Clone, Debug)]
pub enum CatchHandler {
    Value(Expr),
    Block(Block),
    Match(Match),
}

/// `field = value` or `pins[5] = value` in a structure literal.
#[derive(Clone, Debug)]
pub struct Entry {
    pub field: Ident,
    pub indices: Vec<Expr>,
    pub value: Expr,
}

#[derive(Clone, Debug)]
pub struct Match {
    pub comptime: bool,
    pub scrutinee: Expr,
    pub arms: Vec<Arm>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Arm {
    /// Empty for `else`.
    pub patterns: Vec<Pattern>,
    pub body: ArmBody,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum Pattern {
    Value(Expr),
    /// At least one end is given.
    Range {
        low: Option<Expr>,
        high: Option<Expr>,
        inclusive: bool,
    },
    /// A union member and its binding: `Command.move(Position p)`.
    Binding {
        member: Expr,
        ty: Type,
        name: Ident,
    },
}

#[derive(Clone, Debug)]
pub enum ArmBody {
    Expr(Expr),
    Block(Block),
    Fail(Expr),
    Return(Option<Expr>),
    Break(Option<Ident>),
    Continue(Option<Ident>),
}

// ---------------------------------------------------------------- statements

#[derive(Clone, Debug)]
pub struct Block {
    pub items: Vec<Stmt>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssignOp {
    Assign,
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    AddWrap,
    SubWrap,
    MulWrap,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

#[derive(Clone, Debug)]
pub enum StmtKind {
    Decl(Box<Decl>),
    Expr(Expr),
    Assign {
        target: Expr,
        op: AssignOp,
        value: Expr,
    },
    /// `_ = expression;`
    Discard(Expr),
    If {
        condition: Expr,
        then: Block,
        otherwise: Option<Box<Stmt>>,
    },
    While {
        label: Option<Ident>,
        condition: Expr,
        body: Block,
    },
    Loop {
        label: Option<Ident>,
        body: Block,
    },
    For(Box<For>),
    Match(Match),
    Critical(Block),
    /// `comptime if`; at module level its blocks declare into the module.
    ComptimeIf {
        condition: Expr,
        then: Block,
        otherwise: Option<Box<Stmt>>,
    },
    Return(Option<Expr>),
    Fail(Expr),
    Break(Option<Ident>),
    Continue(Option<Ident>),
    Defer {
        on_error: bool,
        body: Box<Stmt>,
    },
    Block(Block),
    /// `...`: code left out of an example.
    Elided,
}

#[derive(Clone, Debug)]
pub struct For {
    pub label: Option<Ident>,
    pub comptime: bool,
    pub index: Option<(Type, Ident)>,
    pub element: (Type, Ident),
    pub source: Expr,
    /// The end of a range `a..b`.
    pub range_end: Option<Expr>,
    pub body: Block,
}

// -------------------------------------------------------------- declarations

#[derive(Clone, Debug)]
pub struct Decl {
    pub qualifiers: Qualifiers,
    pub kind: DeclKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Param {
    pub comptime: bool,
    pub ty: Type,
    pub name: Ident,
}

#[derive(Clone, Debug)]
pub enum Member {
    /// A field; without a name it is reserved.
    Field {
        private: bool,
        annotations: Vec<(Annotation, Span)>,
        ty: Type,
        name: Option<Ident>,
        span: Span,
    },
    Decl(Decl),
    /// `assert(condition);`: the condition, checked for each specialization.
    Assert(Expr),
    /// `comptime if`, `comptime match` or `comptime for`: functions.
    Comptime(Box<Stmt>),
    Elided(Span),
}

#[derive(Clone, Debug)]
pub struct EnumMember {
    pub name: Ident,
    pub value: Option<Expr>,
}

#[derive(Clone, Debug)]
pub enum DeclKind {
    Import {
        path: Vec<Ident>,
        alias: Option<Ident>,
    },
    Var {
        ty: Type,
        name: Ident,
        init: Option<Expr>,
    },
    Function {
        returns: Type,
        /// The other type it is a function of: `i32` in `i32 i32.from(Q16 x)`.
        on: Option<Box<Type>>,
        name: Ident,
        params: Vec<Param>,
        /// `fails` with its list; an empty list is an inferred set.
        fails: Option<Vec<Vec<Ident>>>,
        body: Option<Block>,
    },
    Struct {
        name: Ident,
        params: Option<Vec<Param>>,
        backing: Option<Type>,
        /// None for an opaque `extern struct Name;`.
        members: Option<Vec<Member>>,
    },
    Union {
        name: Ident,
        params: Option<Vec<Param>>,
        tag: Option<Type>,
        members: Vec<Member>,
    },
    Enum {
        name: Ident,
        backing: Option<Type>,
        members: Vec<EnumMember>,
        decls: Vec<Decl>,
        /// The conditions of its assertions.
        asserts: Vec<Expr>,
        /// `comptime if`, `comptime match` and `comptime for`.
        comptime: Vec<Stmt>,
    },
    Errors {
        name: Ident,
        members: Vec<Ident>,
    },
    TypeAlias {
        name: Ident,
        ty: Type,
    },
}
