//! The floating-point formats that the target does not have (see
//! "Floating-point numbers"): code that runs uses one only in a build with
//! `@build.soft_float`. What is evaluated at compile time can use them all.

use std::collections::{HashMap, HashSet};

use super::cgen::FnKey;
use super::eval::Mode;
use super::ty::{Ty, build, processor_has};
use super::{Checker, TypeKind};
use crate::ast::{DeclKind, Expr, ExprKind};
use crate::source::Span;

pub type Format = (u32, u32);

/// Why code that runs cannot use a format.
pub fn missing(format: Format) -> String {
    let shown = match format {
        (5, 10) => "f16".to_string(),
        (8, 23) => "f32".to_string(),
        (11, 52) => "f64".to_string(),
        (e, m) => format!("float({e}, {m})"),
    };
    format!("the target has no {shown}: only software can compute it, which the build enables with --soft-float")
}

impl Checker<'_> {
    /// `@target.has_float(E, M)`: None when an argument is not known.
    pub fn has_float(&mut self, args: &[Expr], span: Span) -> Option<bool> {
        let [e, m] = args else {
            self.error(span, "@target.has_float takes the bits of an exponent and of a mantissa, as in `(8, 23)`");
            return None;
        };
        let mut number = |arg: &Expr| {
            self.expect(arg, &Ty::usize());
            match self.comptime_eval(arg, Some(&Ty::usize()), "") {
                super::ty::Const::Int(n) => Some(n),
                _ => None,
            }
        };
        let (e, m) = (number(e), number(m));
        Some(processor_has(u32::try_from(e?).ok()?, u32::try_from(m?).ok()?))
    }

    /// A format in the values of a type that the program can neither compute
    /// with the processor nor in software. What a pointer reaches is looked
    /// at where it is read.
    pub fn missing_format(&mut self, ty: &Ty) -> Option<Format> {
        fn search(c: &mut Checker, ty: &Ty, seen: &mut HashSet<usize>) -> Option<Format> {
            match ty {
                Ty::Float { exponent, mantissa } if !processor_has(*exponent, *mantissa) => {
                    Some((*exponent, *mantissa))
                }
                Ty::Array(of, _) => search(c, of, seen),
                Ty::Named(id)
                    if matches!(c.types[*id].kind, TypeKind::Struct | TypeKind::Union) && seen.insert(*id) =>
                {
                    c.members(*id).iter().find_map(|m| search(c, &m.ty, seen))
                }
                _ => None,
            }
        }
        if !self.lacks_a_format || build().soft_float {
            return None;
        }
        search(self, ty, &mut HashSet::new())
    }

    /// Whether an operation of running code has its value at compile time,
    /// so that nothing of it runs.
    pub fn runs_nothing(&mut self, e: &Expr, expected: Option<&Ty>) -> bool {
        if !self.lacks_a_format || build().soft_float {
            return false;
        }
        matches!(e.kind, ExprKind::Binary(..) | ExprKind::Unary(..))
            && self
                .quietly(|c| c.eval(e, expected, Mode::Fold))
                .is_ok_and(|tv| matches!(tv.ty, Ty::Bool | Ty::Int { .. } | Ty::Bits(_) | Ty::Char))
    }

    /// Reports the formats that running code uses: once in each function,
    /// and at each global.
    pub fn check_formats(&mut self, running: &HashSet<FnKey>) {
        if !self.lacks_a_format || build().soft_float {
            return;
        }
        let mut errors: HashMap<(Span, Format), String> = HashMap::new();
        for id in 0..self.decls.len() {
            let entry = &self.decls[id];
            if let DeclKind::Var { ty, .. } = &entry.decl.kind
                && !entry.decl.qualifiers.comptime
                && entry.owner.is_none()
            {
                let span = ty.span;
                let ty = self.quietly(|c| c.global_type(id));
                if let Some(format) = self.missing_format(&ty) {
                    errors.insert((span, format), missing(format));
                }
            }
        }
        for key in running {
            for (span, format) in self.formats_of(key) {
                let mut message = missing(format);
                if !key.args.is_empty() || key.instance.is_some_and(|i| !self.types[i].args.is_empty()) {
                    message += &format!(", needed by {}", self.show_specialization(key.decl, key.instance, &key.args));
                }
                // Of several specializations, always the same one.
                let known = errors.entry((span, format)).or_insert_with(|| message.clone());
                if message < *known {
                    *known = message;
                }
            }
        }
        let mut errors: Vec<_> = errors.into_iter().collect();
        errors.sort_by_key(|((span, format), _)| (span.start, *format));
        for ((span, _), message) in errors {
            self.error(span, message);
        }
    }
}
