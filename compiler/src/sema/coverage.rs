//! Exhaustive and non-overlapping `match` (milestone 5), see "Match".
//!
//! Integers, bits and char are covered by intervals; enums, unions, errors
//! and bool by their members. Each arm's patterns must add something not
//! covered yet, and the arms cover every value or end with `else`.

use super::eval::Mode;
use super::failures::Errs;
use super::ty::{Const, Ty, TypeId};
use super::{Checker, TypeKind};
use crate::ast::{Match, Pattern};
use crate::source::Span;

/// What a match goes through.
enum Domain {
    /// Integers from `low` to `high`, both included. Without the type,
    /// only overlaps are found.
    Interval { low: i128, high: i128, ty: Ty, bounded: bool },
    /// Members, by (type, index); bool is (usize::MAX, 0 or 1).
    Members(Vec<(TypeId, usize)>),
}

const BOOL: TypeId = usize::MAX;

impl Checker<'_> {
    /// Checks a match's arms: none covers what another covers, and the
    /// arms cover everything unless one is `else`. Returns whether the
    /// match is exhaustive. `caught` restricts a match on a caught error to
    /// the errors the call can produce.
    pub fn check_coverage(&mut self, m: &Match, scrutinee: &Ty, caught: Option<&Errs>) -> bool {
        let has_else = m.arms.iter().any(|a| a.patterns.is_empty());
        let after = m.arms.iter().skip_while(|a| !a.patterns.is_empty()).nth(1);
        if let Some(arm) = after {
            self.error(arm.span, "this arm is never reached: `else` comes last");
        }
        let domain = match (scrutinee, caught) {
            (_, Some(errs)) if !errs.unknown => Domain::Members(errs.items.clone()),
            (_, Some(_)) => return true,
            (Ty::Int { .. } | Ty::Bits(_) | Ty::Char, _) => {
                let (low, high) = match scrutinee {
                    Ty::Int { signed: true, bits } => (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1),
                    Ty::Int { signed: false, bits } | Ty::Bits(bits) => (0, (1i128 << bits) - 1),
                    _ => (0, 255),
                };
                Domain::Interval { low, high, ty: scrutinee.clone(), bounded: true }
            }
            // A scrutinee the example leaves undeclared: its integer patterns
            // can still overlap.
            (Ty::Unknown, _) => {
                Domain::Interval { low: i128::MIN / 2, high: i128::MAX / 2, ty: Ty::Unknown, bounded: false }
            }
            (Ty::Bool, _) => Domain::Members(vec![(BOOL, 0), (BOOL, 1)]),
            (Ty::Named(id), _)
                if matches!(self.types[*id].kind, TypeKind::Enum | TypeKind::Union | TypeKind::Errors) =>
            {
                if self.types[*id].elided {
                    return true;
                }
                let count = self.members(*id).len();
                Domain::Members((0..count).map(|i| (*id, i)).collect())
            }
            _ => return true,
        };
        let closing = Span { start: m.span.end.saturating_sub(1), end: m.span.end };
        let saved_steps = self.steps;
        let result = match domain {
            Domain::Interval { low, high, ty, bounded } => {
                self.cover_intervals(m, low, high, &ty, has_else || !bounded, closing)
            }
            Domain::Members(universe) => self.cover_members(m, &universe, scrutinee, has_else, closing),
        };
        self.steps = saved_steps;
        result.unwrap_or(true)
    }

    /// A pattern's value, without reporting: patterns are checked already.
    fn pattern_value(&mut self, e: &crate::ast::Expr, ty: &Ty) -> Option<Const> {
        let saved = self.diags.len();
        let value = self.eval(e, Some(ty), Mode::Comptime).ok().map(|tv| tv.value);
        self.diags.truncate(saved);
        value
    }

    fn cover_intervals(
        &mut self,
        m: &Match,
        low: i128,
        high: i128,
        ty: &Ty,
        has_else: bool,
        closing: Span,
    ) -> Option<bool> {
        let mut covered: Vec<(i128, i128)> = Vec::new();
        for arm in &m.arms {
            for pattern in &arm.patterns {
                let (a, b, span) = match pattern {
                    Pattern::Value(e) => {
                        let Const::Int(v) = self.pattern_value(e, ty)? else { return None };
                        (v, v, e.span)
                    }
                    Pattern::Range { low: l, high: h, inclusive } => {
                        let a = match l {
                            Some(l) => {
                                let Const::Int(a) = self.pattern_value(l, ty)? else { return None };
                                a
                            }
                            None => low,
                        };
                        let b = match h {
                            Some(h) => {
                                let Const::Int(b) = self.pattern_value(h, ty)? else { return None };
                                if *inclusive { b } else { b - 1 }
                            }
                            None => high,
                        };
                        let span = match (l, h) {
                            (Some(l), Some(h)) => l.span.to(h.span),
                            (Some(end), None) | (None, Some(end)) => end.span,
                            (None, None) => return None,
                        };
                        (a, b, span)
                    }
                    Pattern::Binding { .. } => return None,
                };
                if a > b {
                    continue;
                }
                if let Some(&(c, d)) = covered.iter().find(|(c, d)| *c <= b && a <= *d) {
                    let shown = self.interval_text(a.max(c), b.min(d), (low, high), ty);
                    self.error(span, format!("{shown} is already covered"));
                }
                covered.push((a, b));
            }
        }
        if has_else {
            return Some(true);
        }
        covered.sort();
        let mut next = low;
        for (a, b) in covered {
            if a > next {
                break;
            }
            next = next.max(b.saturating_add(1));
        }
        if next <= high {
            let end = covered_end(m, next, high, self, ty).unwrap_or(high);
            let shown = self.interval_text(next, end, (low, high), ty);
            self.error(closing, format!("{shown} is not covered: add an arm for it, or `else`"));
            return Some(false);
        }
        Some(true)
    }

    /// An interval as a pattern writes it: `5`, `5..10`, `128..`, and `..0`
    /// for a signed integer, whose lowest value says little.
    fn interval_text(&self, a: i128, b: i128, (low, high): (i128, i128), ty: &Ty) -> String {
        let value = |v: i128| match ty {
            Ty::Char if (0x20..0x7F).contains(&v) => format!("'{}'", v as u8 as char),
            Ty::Bits(n) if *n < 8 => format!("0b{v:0width$b}", width = *n as usize),
            Ty::Bits(n) => format!("0x{v:0width$X}", width = n.div_ceil(4) as usize),
            _ => v.to_string(),
        };
        if a == b {
            value(a)
        } else if b == high {
            format!("{}..", value(a))
        } else if a == low && a < 0 {
            format!("..{}", value(b + 1))
        } else {
            format!("{}..{}", value(a), value(b + 1))
        }
    }

    fn cover_members(
        &mut self,
        m: &Match,
        universe: &[(TypeId, usize)],
        scrutinee: &Ty,
        has_else: bool,
        closing: Span,
    ) -> Option<bool> {
        let mut covered: Vec<(TypeId, usize)> = Vec::new();
        for arm in &m.arms {
            for pattern in &arm.patterns {
                let (e, span) = match pattern {
                    Pattern::Value(e) => (e, e.span),
                    Pattern::Binding { member, .. } => (member, member.span),
                    Pattern::Range { .. } => return None,
                };
                let member = match self.pattern_value(e, scrutinee)? {
                    Const::Member(t, i, _) => (t, i),
                    Const::Bool(b) => (BOOL, b as usize),
                    _ => return None,
                };
                if covered.contains(&member) {
                    let shown = self.member_text(member);
                    self.error(span, format!("{shown} is already covered"));
                }
                covered.push(member);
            }
        }
        if has_else {
            return Some(true);
        }
        if let Some(missing) = universe.iter().find(|u| !covered.contains(u)) {
            let shown = self.member_text(*missing);
            self.error(closing, format!("{shown} is not covered: add an arm for it, or `else`"));
            return Some(false);
        }
        Some(true)
    }

    fn member_text(&mut self, (t, i): (TypeId, usize)) -> String {
        if t == BOOL {
            return (i == 1).to_string();
        }
        self.error_name((t, i))
    }
}

/// The end of the first gap starting at `start`: just before the next
/// covered value.
fn covered_end(m: &Match, start: i128, high: i128, c: &mut Checker, ty: &Ty) -> Option<i128> {
    let mut end = high;
    for arm in &m.arms {
        for pattern in &arm.patterns {
            let a = match pattern {
                Pattern::Value(e) => match c.pattern_value(e, ty)? {
                    Const::Int(v) => v,
                    _ => return None,
                },
                // It starts below everything: no gap ends there.
                Pattern::Range { low: None, .. } => continue,
                Pattern::Range { low: Some(low), .. } => match c.pattern_value(low, ty)? {
                    Const::Int(v) => v,
                    _ => return None,
                },
                Pattern::Binding { .. } => return None,
            };
            if a > start {
                end = end.min(a - 1);
            }
        }
    }
    Some(end)
}
