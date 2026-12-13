//! The rounding steps of [7.4], and the single-rounding rule.
//!
//! [7.4] names them: "**Rounding steps** are the places where digits can be lost: a
//! division, a call of `strFixed` (9.2), a call of `divide` or `rescale` without a
//! mode, and the final assignment. Without `rounded`, losing a non-zero digit at any
//! of them raises `LostPrecision`. With `rounded`, each rounds half away from zero."
//!
//! And then the exception that makes the common case right:
//!
//! > **Single rounding.** If the right-hand side of a `rounded` assignment is a single
//! > division, or a single `strFixed`, `divide` or `rescale` call without a mode
//! > (possibly in parentheses), it is rounded once, to the smaller of its own scale and
//! > the destination's scale, so the assignment loses nothing more. Elsewhere in an
//! > expression, each division and `strFixed` rounds at its own scale, and the
//! > assignment then rounds again, which can differ from rounding once.
//!
//! This module decides, for one right-hand side, which of the two shapes it is. The
//! rule is **syntactic**: it is about the shape of the expression, not its value, which
//! is why the parser keeps `Paren` nodes [6].
//!
//! Phase 2 uses the answer for one diagnostic (a `rounded` assignment that rounds more
//! than once, which `justification.md` §3 records as the known weakness of the design).
//! Phase 3 lowering uses it for the thing it exists for: deciding, per assignment,
//! whether to emit one rounding at the smaller of the two scales or a rounding per step
//! followed by another at the assignment.
//!
//! A call cannot be classified from the syntax alone, because a module may declare its
//! own `divide` and hide the library's [4.1]. The caller passes a classifier that knows
//! which names reach the library.

use alm_core::span::Span;

use crate::ast::{Call, Expr, ExprKind, Selector};

/// Which kind of rounding step this is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// `a / b` [7.4].
    Division,
    /// `strFixed(s, k)` [9.2].
    StrFixed,
    /// `divide(a, b, k)` — **without** a mode. With one it "rounds as the mode says,
    /// never raises `LostPrecision`, and is not affected by `rounded`" [7.4], so it is
    /// not a rounding step at all.
    Divide,
    /// `rescale(x, k)`, without a mode, for the same reason.
    Rescale,
}

impl Kind {
    pub const fn describe(self) -> &'static str {
        match self {
            Kind::Division => "a division",
            Kind::StrFixed => "a call of `strFixed`",
            Kind::Divide => "a call of `divide` without a mode",
            Kind::Rescale => "a call of `rescale` without a mode",
        }
    }
}

/// One rounding step, and where it is written.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Step {
    pub kind: Kind,
    pub span: Span,
}

/// Every rounding step in an expression, in evaluation order (left to right [6]).
pub fn steps(e: &Expr, classify: &impl Fn(&Call) -> Option<Kind>) -> Vec<Step> {
    let mut out = Vec::new();
    walk(e, classify, &mut out);
    out
}

/// The single rounding step the whole right-hand side is, if it is one.
///
/// "A single division, or a single `strFixed`, `divide` or `rescale` call without a
/// mode (possibly in parentheses)": the outermost expression must itself be the step,
/// and it must be the only one — `(a / b) / c` is two, and `a / b + 0` has one but is
/// not it.
pub fn single(e: &Expr, classify: &impl Fn(&Call) -> Option<Kind>) -> Option<Step> {
    let all = steps(e, classify);
    if all.len() != 1 {
        return None;
    }
    let outermost = outermost_step(e, classify)?;
    (outermost == all[0]).then_some(outermost)
}

/// The step the expression *is*, with parentheses peeled, if any.
fn outermost_step(e: &Expr, classify: &impl Fn(&Call) -> Option<Kind>) -> Option<Step> {
    match &e.kind {
        ExprKind::Paren(inner) => outermost_step(inner, classify),
        ExprKind::Binary {
            op: crate::ast::BinOp::Divide,
            ..
        } => Some(Step {
            kind: Kind::Division,
            span: e.span,
        }),
        // A call with selectors on its result is not the step: the selection is.
        ExprKind::Call { call, selectors } if selectors.is_empty() => {
            classify(call).map(|kind| Step {
                kind,
                span: call.span,
            })
        }
        _ => None,
    }
}

fn walk(e: &Expr, classify: &impl Fn(&Call) -> Option<Kind>, out: &mut Vec<Step>) {
    match &e.kind {
        ExprKind::Binary { op, left, right } => {
            // Left to right, so that the steps come out in evaluation order.
            walk(left, classify, out);
            if *op == crate::ast::BinOp::Divide {
                out.push(Step {
                    kind: Kind::Division,
                    span: e.span,
                });
            }
            walk(right, classify, out);
        }
        ExprKind::Call { call, selectors } => {
            for a in &call.args {
                walk(a, classify, out);
            }
            if let Some(kind) = classify(call) {
                out.push(Step {
                    kind,
                    span: call.span,
                });
            }
            for s in selectors {
                if let Selector::Index(i) = s {
                    walk(i, classify, out);
                }
            }
        }
        ExprKind::Designator(d) => {
            for s in &d.selectors {
                if let Selector::Index(i) = s {
                    walk(i, classify, out);
                }
            }
        }
        ExprKind::Paren(inner) | ExprKind::Not(inner) | ExprKind::Negate(inner) => {
            walk(inner, classify, out);
        }
        ExprKind::NewArray { length, .. } => walk(length, classify, out),
        ExprKind::Int { .. }
        | ExprKind::Fixed { .. }
        | ExprKind::Char(_)
        | ExprKind::Str(_)
        | ExprKind::Bool(_)
        | ExprKind::Nil
        | ExprKind::New(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alm_core::diag::{Diagnostics, SourceMap};

    /// Parse one expression by parsing a program around it.
    fn rhs(text: &str) -> Expr {
        let source = format!("proc start()\n  var x: fixed(9,4);\nbegin\n  x := {text};\nend;\n");
        let id = alm_core::span::SourceId(0);
        let mut diags = Diagnostics::new();
        let tokens = crate::lex::lex(id, &source, &mut diags);
        let program = crate::parse::parse(id, &tokens, &mut diags);
        let mut sources = SourceMap::new();
        sources.add("Main", source.clone());
        assert!(
            !diags.has_errors(),
            "{text} must parse: {:?}",
            diags
                .items()
                .iter()
                .map(|d| d.render(&sources))
                .collect::<Vec<_>>()
        );
        let crate::ast::DeclKind::Proc { body, .. } = &program.decls[0].kind else {
            unreachable!("one procedure")
        };
        let crate::ast::StmtKind::Assign { value, .. } = &body.body[0].kind else {
            unreachable!("one assignment")
        };
        value.clone()
    }

    /// The library's `strFixed`, `divide` and `rescale`, by name and arity, as the
    /// checker classifies them when nothing hides them.
    fn library(call: &Call) -> Option<Kind> {
        match (call.callee.name.text.as_str(), call.args.len()) {
            ("strFixed", 2) => Some(Kind::StrFixed),
            ("divide", 3) => Some(Kind::Divide),
            ("rescale", 2) => Some(Kind::Rescale),
            _ => None,
        }
    }

    fn kinds(text: &str) -> Vec<Kind> {
        steps(&rhs(text), &library)
            .into_iter()
            .map(|s| s.kind)
            .collect()
    }

    #[test]
    fn a_division_is_a_rounding_step() {
        assert_eq!(kinds("a / b"), vec![Kind::Division]);
        assert_eq!(kinds("a div b"), vec![], "`div` loses nothing [7.3]");
        assert_eq!(kinds("a * b + c"), vec![], "`+ - *` are exact [7.4]");
    }

    #[test]
    fn divide_and_rescale_are_steps_only_without_a_mode() {
        assert_eq!(kinds("divide(a, b, 2)"), vec![Kind::Divide]);
        assert_eq!(kinds("rescale(a, 2)"), vec![Kind::Rescale]);
        assert_eq!(kinds("strFixed(s, 2)"), vec![Kind::StrFixed]);
        // "A call with a mode rounds as the mode says, never raises `LostPrecision`,
        // and is not affected by `rounded`" [7.4].
        assert_eq!(kinds("divide(a, b, 2, RoundHalfEven)"), vec![]);
        assert_eq!(kinds("rescale(a, 2, RoundFloor)"), vec![]);
    }

    #[test]
    fn steps_come_out_in_evaluation_order() {
        assert_eq!(
            kinds("a / b + strFixed(s, 2) + rescale(c, 1)"),
            vec![Kind::Division, Kind::StrFixed, Kind::Rescale]
        );
    }

    #[test]
    fn nested_expressions_are_searched() {
        assert_eq!(kinds("(a / b) * (c / d)"), vec![Kind::Division; 2]);
        assert_eq!(
            kinds("divide(a / b, c, 2)"),
            vec![Kind::Division, Kind::Divide]
        );
        assert_eq!(kinds("_(a / b)"), vec![Kind::Division]);
        assert_eq!(kinds("t[a / b]"), vec![Kind::Division]);
    }

    #[test]
    fn the_single_rounding_case_is_the_whole_right_hand_side() {
        for text in [
            "a / b",
            "(a / b)",
            "((a / b))",
            "divide(a, b, 2)",
            "rescale(a, 2)",
            "strFixed(s, 2)",
        ] {
            assert!(
                single(&rhs(text), &library).is_some(),
                "{text} is a single rounding [7.4]"
            );
        }
    }

    #[test]
    fn anything_else_rounds_at_every_step() {
        for text in [
            "a / b + 0v00", // one step, but the side is not it
            "(a / b) / c",  // two steps
            "a * b",        // no step: the assignment is the only rounding
            "divide(a, b, 2) + 0v00",
            "_(a / b)", // the side is a negation, not the division
        ] {
            assert!(
                single(&rhs(text), &library).is_none(),
                "{text} is not a single rounding [7.4]"
            );
        }
    }
}
