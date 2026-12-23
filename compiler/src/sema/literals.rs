//! Number literals of a type (see "Number literals of a type"): a structure
//! or a union that declares `from(str)` takes them, and the compiler calls it
//! with the text of the literal.

use super::eval::{Mode, Stop, Tv};
use super::ty::{Const, Ty, TypeId};
use super::{Checker, DeclId, TypeKind};
use crate::ast::{BinaryOp, Expr, ExprKind, UnaryOp};
use crate::source::Span;

/// The value of a literal, or why the type cannot hold it: no message when
/// the evaluation met an error that is reported elsewhere.
pub type LiteralValue = Result<Const, Option<String>>;

/// The text of a number literal, as `from(str)` receives it: with its sign,
/// without the `_`.
pub fn number_literal(e: &Expr) -> Option<String> {
    match &e.kind {
        ExprKind::Int(text) | ExprKind::Float(text) => Some(text.replace('_', "")),
        ExprKind::Unary(UnaryOp::Negate, inner) => match &inner.kind {
            ExprKind::Int(_) | ExprKind::Float(_) => Some(format!("-{}", number_literal(inner)?)),
            _ => None,
        },
        _ => None,
    }
}

/// A literal, or an expression made only of literals: it takes the type of
/// its context.
pub fn is_literalish(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int(_) | ExprKind::Float(_) => true,
        ExprKind::Paren(inner) | ExprKind::Unary(UnaryOp::Negate, inner) => is_literalish(inner),
        ExprKind::Binary(op, l, r) => !is_comparison(*op) && is_literalish(l) && is_literalish(r),
        _ => false,
    }
}

pub fn is_comparison(op: BinaryOp) -> bool {
    matches!(op, BinaryOp::Eq | BinaryOp::Ne | BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge)
}

impl Checker<'_> {
    /// The `from(str)` that a type declares.
    pub fn from_str_of(&mut self, id: TypeId) -> Option<DeclId> {
        if !matches!(self.types[id].kind, TypeKind::Struct | TypeKind::Union) {
            return None;
        }
        let set = self.namespace_entries(id, "from");
        set.into_iter().find(|&f| {
            let info = self.quietly(|c| c.signature(f, Some(id)));
            matches!(&info.params[..], [p] if p.ty == Ty::Str) && info.returns == Ty::Named(id)
        })
    }

    /// The type that takes a number literal, the text it receives and its
    /// function, when the context expects one that declares `from(str)`.
    pub fn taken_literal(&mut self, e: &Expr, expected: Option<&Ty>) -> Option<(TypeId, String, DeclId)> {
        let Some(Ty::Named(id)) = expected else { return None };
        let text = number_literal(e)?;
        Some((*id, text, self.from_str_of(*id)?))
    }

    /// Checks a literal that a type takes.
    pub fn check_literal(&mut self, id: TypeId, text: &str, from: DeclId, span: Span) {
        let entry = &self.decls[from];
        if entry.module != self.ctx.module && !entry.decl.qualifiers.public {
            let message =
                format!("from(str) of {} is private to {}", self.types[id].name, self.module_name(entry.module));
            self.error(span, message);
            return;
        }
        if let Err(Some(message)) = self.literal_value(id, text, from, span) {
            self.error(span, message);
        }
    }

    /// Why a structure or a union takes no number literal.
    pub fn takes_no_literal(&self, ty: &Ty) -> Option<String> {
        match ty {
            Ty::Named(id) if matches!(self.types[*id].kind, TypeKind::Struct | TypeKind::Union) => {
                Some(format!("{} does not declare from(str)", self.show(ty)))
            }
            _ => None,
        }
    }

    /// `T.from(text)`, computed once for each text.
    pub fn literal_value(&mut self, id: TypeId, text: &str, from: DeclId, span: Span) -> LiteralValue {
        if !self.is_concrete(&Ty::Named(id)) {
            return Err(None);
        }
        let key = (id, text.to_string());
        if let Some(known) = self.literals.get(&key) {
            return known.clone();
        }
        let shown = self.types[id].name.clone();
        let circular = format!("{shown}.from(str) needs the {shown} {text} to compute it");
        self.literals.insert(key.clone(), Err(Some(circular)));
        // An evaluation of its own, whatever asks for it.
        let frames = std::mem::take(&mut self.frames);
        let steps = std::mem::replace(&mut self.steps, 0);
        let speculative = std::mem::replace(&mut self.speculative, 0);
        let argument = Tv::new(Const::Str(text.as_bytes().into()), Ty::Str);
        let result = self.call(from, Some(id), vec![argument], span, Mode::Comptime);
        let value = match result {
            Ok(tv) if tv.value == Const::Unknown => Err(None),
            Ok(tv) => Ok(tv.value),
            Err(Stop::Fail(error)) => Err(Some(format!("{}: {shown} cannot hold {text}", self.show_value(&error)))),
            Err(stop) => {
                let reported = std::mem::take(self.diags);
                self.report_stop(stop, span, &format!("{shown} {text}"));
                let found = std::mem::replace(self.diags, reported);
                Err(found.into_iter().next().map(|d| d.message))
            }
        };
        self.frames = frames;
        self.steps = steps;
        self.speculative = speculative;
        self.literals.insert(key, value.clone());
        value
    }
}
