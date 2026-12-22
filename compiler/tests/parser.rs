//! The parser on the constructs where types and expressions share their
//! syntax, and on the places the grammar makes it guess.

use jackc::ast::*;
use jackc::diag::Diagnostic;
use jackc::parser::{Mode, parse};

fn parse_ok(mode: Mode, text: &str) -> Module {
    let mut diags: Vec<Diagnostic> = Vec::new();
    let module = parse(text, 0, text.len(), mode, &mut diags);
    assert!(diags.is_empty(), "unexpected errors in {text:?}: {diags:?}");
    module
}

fn snippet(text: &str) -> Vec<Stmt> {
    parse_ok(Mode::Snippet, text).items
}

fn errors(mode: Mode, text: &str) -> Vec<String> {
    let mut diags = Vec::new();
    parse(text, 0, text.len(), mode, &mut diags);
    diags.into_iter().map(|d| d.message).collect()
}

fn only(text: &str) -> StmtKind {
    let mut items = snippet(text);
    assert_eq!(items.len(), 1, "{items:?}");
    items.remove(0).kind
}

fn var(kind: StmtKind) -> (Qualifiers, Type, String, Option<Expr>) {
    let StmtKind::Decl(decl) = kind else { panic!("not a declaration: {kind:?}") };
    match *decl {
        Decl { qualifiers, kind: DeclKind::Var { ty, name, init }, .. } => (qualifiers, ty, name.name, init),
        other => panic!("not a variable: {other:?}"),
    }
}

fn decl(stmt: &Stmt) -> &Decl {
    match &stmt.kind {
        StmtKind::Decl(decl) => decl,
        other => panic!("not a declaration: {other:?}"),
    }
}

#[test]
fn a_type_and_a_name_make_a_declaration() {
    let (_, ty, name, _) = var(only("u32* p = &counter;"));
    assert_eq!(name, "p");
    assert!(matches!(ty.suffixes.as_slice(), [TypeSuffix::Pointer]));
}

#[test]
fn an_index_on_the_left_is_an_assignment() {
    match only("values[next_index()] = read_sensor();") {
        StmtKind::Assign { target, op: AssignOp::Assign, .. } => assert!(matches!(target.kind, ExprKind::Index(..))),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_qualified_type_in_an_expression() {
    let (q, ty, _, init) = var(only("comptime volatile Gpio* gpioa = volatile Gpio*.from(0x4800_0000);"));
    assert!(q.comptime);
    assert_eq!(ty.qualifiers, vec![TypeQualifier::Volatile]);
    let ExprKind::Call(callee, arguments) = init.unwrap().kind else { panic!() };
    assert_eq!(arguments.len(), 1);
    let ExprKind::Member(target, member) = callee.kind else { panic!() };
    assert_eq!(member.name, "from");
    let ExprKind::Type(ty) = target.kind else { panic!("{:?}", target.kind) };
    assert_eq!(ty.qualifiers, vec![TypeQualifier::Volatile]);
    assert!(matches!(ty.suffixes.as_slice(), [TypeSuffix::Pointer]));
}

#[test]
fn a_pointer_type_before_a_member() {
    let (_, _, _, init) = var(only("comptime u32* boot = u32*.from(0x2000_0000);"));
    let ExprKind::Call(callee, _) = init.unwrap().kind else { panic!() };
    let ExprKind::Member(target, _) = callee.kind else { panic!() };
    assert!(matches!(target.kind, ExprKind::PointerType(_)));
}

#[test]
fn shared_before_a_pointer_qualifies_the_pointer() {
    let (q, ty, _, _) = var(only("shared u32* p = &ticks;"));
    assert!(!q.shared);
    assert_eq!(ty.qualifiers, vec![TypeQualifier::Shared]);
    let (q, ty, _, _) = var(only("shared (in u8[]) active = buffer[..];"));
    assert!(q.shared);
    assert!(matches!(ty.base, TypeBase::Paren(_)));
    let (q, _, _, _) = var(only("shared u32 ticks = 0;"));
    assert!(q.shared);
}

#[test]
fn match_bindings() {
    let StmtKind::Match(m) =
        only("match (c) { Command.move(Position* p) => { p.x = 0; }, Optional(u16).some(u16 v) => v, else => {}, }")
    else {
        panic!()
    };
    assert_eq!(m.arms.len(), 3);
    let [Pattern::Binding { ty, name, .. }] = m.arms[0].patterns.as_slice() else { panic!() };
    assert_eq!(name.name, "p");
    assert!(matches!(ty.suffixes.as_slice(), [TypeSuffix::Pointer]));
    let [Pattern::Binding { member, name, .. }] = m.arms[1].patterns.as_slice() else { panic!() };
    assert_eq!(name.name, "v");
    assert!(matches!(member.kind, ExprKind::Member(..)));
    assert!(m.arms[2].patterns.is_empty());
}

#[test]
fn ranges_in_patterns() {
    let (_, _, _, init) = var(only("bool b = match (c) { 'a'..='z', 0..10 => true, 64.. => false, else => false };"));
    let ExprKind::Match(m) = init.unwrap().kind else { panic!() };
    assert!(matches!(m.arms[0].patterns[0], Pattern::Range { inclusive: true, high: Some(_), .. }));
    assert!(matches!(m.arms[0].patterns[1], Pattern::Range { inclusive: false, high: Some(_), .. }));
    assert!(matches!(m.arms[1].patterns[0], Pattern::Range { high: None, .. }));
    let (_, _, _, init) = var(only("bool b = match (c) { ..0 => true, ..='z', 5 => false };"));
    let ExprKind::Match(m) = init.unwrap().kind else { panic!() };
    assert!(matches!(m.arms[0].patterns[0], Pattern::Range { low: None, high: Some(_), inclusive: false }));
    assert!(matches!(m.arms[1].patterns[0], Pattern::Range { low: None, high: Some(_), inclusive: true }));
}

#[test]
fn catch_is_the_loosest() {
    let (_, _, _, init) = var(only("u16 safe = read_sensor() catch 0 + 1;"));
    let ExprKind::Catch { binding: None, handler, .. } = init.unwrap().kind else { panic!() };
    let CatchHandler::Value(value) = *handler else { panic!() };
    assert!(matches!(value.kind, ExprKind::Binary(BinaryOp::Add, ..)));
}

#[test]
fn catch_with_a_binding() {
    let (_, _, _, init) = var(only("u16 v = read() catch (e) match (e) { E.a => 0, else => fail e, };"));
    let ExprKind::Catch { binding: Some(binding), handler, .. } = init.unwrap().kind else { panic!() };
    assert_eq!(binding.name, "e");
    assert!(matches!(*handler, CatchHandler::Match(_)));
}

#[test]
fn structure_literals() {
    let (_, _, _, init) = var(only("Moder m = Moder { ..gpioa.moder, pins[5] = PinMode.output };"));
    let ExprKind::StructLiteral { base: Some(_), entries, .. } = init.unwrap().kind else { panic!() };
    assert_eq!(entries[0].field.name, "pins");
    assert_eq!(entries[0].indices.len(), 1);
}

#[test]
fn function_types() {
    let (q, ty, name, _) = var(only("comptime fn void(u8)[2] actions = [blink, beep];"));
    assert!(q.comptime);
    assert_eq!(name, "actions");
    let TypeBase::Function { parameters, .. } = &ty.base else { panic!() };
    assert_eq!(parameters.len(), 1);
    assert!(matches!(ty.suffixes.as_slice(), [TypeSuffix::Array(_)]));
}

#[test]
fn descriptions() {
    let (_, ty, name, _) = var(only("@values.type other = values;"));
    assert_eq!(name, "other");
    assert!(matches!(ty.base, TypeBase::Description(_)));
    let (_, _, _, init) = var(only("comptime usize s = @(Array(10)).size;"));
    let ExprKind::Member(target, _) = init.unwrap().kind else { panic!() };
    let ExprKind::Describe(inner) = target.kind else { panic!() };
    assert!(matches!(inner.kind, ExprKind::Call(..)));
}

#[test]
fn format_placeholders_are_expressions() {
    let StmtKind::Expr(call) = only(r#"print(f"{field.name} = {packet.@(field.name)} {value:08} {{x}}");"#) else {
        panic!()
    };
    let ExprKind::Call(_, arguments) = call.kind else { panic!() };
    let ExprKind::Format(pieces) = &arguments[0].kind else { panic!() };
    let placeholders: Vec<_> = pieces
        .iter()
        .filter_map(|p| match p {
            FormatPiece::Placeholder { expr, options } => Some((expr, options)),
            _ => None,
        })
        .collect();
    assert_eq!(placeholders.len(), 3);
    assert!(matches!(placeholders[1].0.kind, ExprKind::NamedMember(..)));
    assert_eq!(placeholders[2].1.as_deref(), Some("08"));
}

#[test]
fn for_with_an_index() {
    let StmtKind::For(f) = only("for (usize i, u8 sample : samples) { }") else { panic!() };
    assert_eq!(f.index.unwrap().1.name, "i");
    assert_eq!(f.element.1.name, "sample");
    let StmtKind::For(f) = only("for (u8 i : 0..256) { }") else { panic!() };
    assert!(f.range_end.is_some());
}

#[test]
fn declarations_in_types() {
    let items = snippet(
        "public padded struct Vector(comptime type T, comptime usize capacity) {
            private T[capacity] items;
            usize length;
            b4;
            public comptime usize max = capacity;
            public Vector init() { ... }
        }
        enum Direction { north, east, public Direction opposite(Direction self) { ... } }",
    );
    let Decl { qualifiers, kind: DeclKind::Struct { members: Some(members), params: Some(params), .. }, .. } =
        decl(&items[0])
    else {
        panic!()
    };
    assert!(qualifiers.annotations.iter().any(|(a, _)| matches!(a, Annotation::Padded)));
    assert_eq!(params.len(), 2);
    assert!(matches!(&members[0], Member::Field { private: true, name: Some(_), .. }));
    assert!(matches!(&members[2], Member::Field { name: None, .. }));
    assert!(matches!(&members[3], Member::Decl(_)));
    assert!(matches!(&members[4], Member::Decl(Decl { kind: DeclKind::Function { .. }, .. })));
    let Decl { kind: DeclKind::Enum { members, decls, .. }, .. } = decl(&items[1]) else { panic!() };
    assert_eq!(members.len(), 2);
    assert_eq!(decls.len(), 1);
}

#[test]
fn annotation_words_are_names_elsewhere() {
    let items = snippet("struct Task { usize stack; } extern stack(64) calls(a, b) void run(in Task* task);");
    let Decl { qualifiers, kind: DeclKind::Function { body: None, .. }, .. } = decl(&items[1]) else { panic!() };
    assert!(qualifiers.external.is_some());
    assert_eq!(qualifiers.annotations.len(), 2);
}

#[test]
fn modules_hold_declarations_only() {
    parse_ok(Mode::Module, "comptime if (x) { public u32 a = 1; } else { comptime panic(\"no\"); }\nassert(a == 1);");
    assert_eq!(errors(Mode::Module, "configure();"), ["a module holds declarations only"]);
}

#[test]
fn one_error_per_statement() {
    let messages = errors(Mode::Snippet, "if (ready) flush();\nu32 a = 1;\nx = y = 1;\nu32 b = 2;");
    assert_eq!(messages.len(), 2, "{messages:?}");
}

#[test]
fn only_extern_leaves_out_a_body_or_an_initializer() {
    parse_ok(Mode::Module, "extern stack(8) u32 tick();\nextern mut u32 SystemCoreClock;");
    assert_eq!(errors(Mode::Module, "u32 missing;").len(), 1);
    assert_eq!(errors(Mode::Snippet, "log(x)\nreset();").len(), 1);
}

#[test]
fn a_missing_semicolon_is_reported_on_its_own_line() {
    let text = "u32 a = 1\nu32 b = 2;";
    let mut diags = Vec::new();
    parse(text, 0, text.len(), Mode::Snippet, &mut diags);
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0].span.start, "u32 a = 1".len());
}

/// A file can end in the middle of anything.
#[test]
fn files_cut_short() {
    let text =
        "str a = \"\\x41\\u{41}\\\\\"; char b = '\\''; void f() { g(f\"{b:04}\\n\"); /* c */ } u32 x = 0x1.5e-3;";
    for end in 0..text.len() {
        for mode in [Mode::Module, Mode::Snippet] {
            let mut diags = Vec::new();
            parse(&text[..end], 0, end, mode, &mut diags);
            assert!(diags.iter().all(|d| d.span.start <= d.span.end && d.span.start <= end), "{}", &text[..end]);
        }
    }
}

/// Whatever is missing from a program, the parser reports something and
/// ends: each word and symbol of the examples is left out in turn.
#[test]
fn broken_programs_are_reported() {
    let dir = jackc::examples::collect(std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../documentation/language_references"
    )));
    assert!(dir.len() > 100);
    std::thread::scope(|scope| {
        for files in dir.chunks(dir.len().div_ceil(4)) {
            scope.spawn(move || {
                for file in files {
                    let text = std::fs::read_to_string(file).unwrap();
                    let mut ignored = Vec::new();
                    for token in jackc::lexer::lex(&text, 0, text.len(), &mut ignored) {
                        let broken = format!("{}{}", &text[..token.span.start], &text[token.span.end..]);
                        for mode in [Mode::Module, Mode::Snippet] {
                            let mut diags = Vec::new();
                            parse(&broken, 0, broken.len(), mode, &mut diags);
                            assert!(diags.iter().all(|d| d.span.end <= broken.len()), "{}", file.display());
                        }
                        // Cut short there.
                        parse(&text[..token.span.start], 0, token.span.start, Mode::Module, &mut Vec::new());
                    }
                }
            });
        }
    });
}
