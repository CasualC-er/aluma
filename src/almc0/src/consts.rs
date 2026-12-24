//! The constant expression evaluator [4].
//!
//! "Constants are compile-time constant expressions, usable wherever a size is needed
//! (`array [Size] of int`, `fixed(Digits, 2)`)", and "`enum A, B, C;` declares the
//! `int` constants 0, 1 and 2 in order".
//!
//! Arithmetic is the same arithmetic the runtime uses (`alm_core::decimal`), so a
//! folded constant and a computed value cannot disagree. `int` is checked `i64` [7.3];
//! a `fixed` intermediate is unbounded [7.4].
//!
//! Errors reported here are the runtime exceptions of [7.5] turned into compile errors,
//! which is what they are when the operands are constants: `Overflow`, `DivideByZero`
//! and `LostPrecision` cannot be caught at compile time, so a program that would raise
//! one in a constant is rejected.
//!
//! ## What is not constant
//!
//! A procedure call is rejected, which is **amendment A-004**: the reference does not
//! settle it, and the decision is that a constant must be determined by the program
//! text alone. If a call could appear, a constant's value would come from executing
//! something — the library's semantics or a procedure's body — so the compiler would
//! have to agree with the runtime about that execution in order to agree about the
//! constant, and the IR the Phase 10 differential compares would depend on two
//! implementations of the library agreeing rather than on the front end.
//!
//! The cost is that `array [power(2, 10)] of int` must be written with a named
//! constant. No example in the three documents is affected.

use std::collections::BTreeMap;

use alm_core::decimal::{Decimal, Rounding};
use alm_core::diag::Diagnostics;
use alm_core::span::Span;

use crate::ast::*;
use crate::load::Loaded;

/// The value of a constant expression.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ConstValue {
    /// A checked `i64` [7.3]. Untagged: "literals have no tag" [7.4].
    Int(i64),
    /// An exact decimal of some scale [7.4].
    Fixed(Decimal),
    Bool(bool),
    Char(char),
}

impl ConstValue {
    pub const fn describe(&self) -> &'static str {
        match self {
            ConstValue::Int(_) => "an `int`",
            ConstValue::Fixed(_) => "a `fixed` value",
            ConstValue::Bool(_) => "a `bool`",
            ConstValue::Char(_) => "a `char`",
        }
    }

    /// The value as a count, for `array [n] of T` and `fixed(p, s)`.
    pub fn as_int(&self) -> Option<i64> {
        match self {
            ConstValue::Int(v) => Some(*v),
            _ => None,
        }
    }

    /// `int` and `fixed` mix: "an `int` acts as a `fixed` of scale 0" [7.4].
    fn as_decimal(&self) -> Option<Decimal> {
        match self {
            ConstValue::Int(v) => Some(Decimal::from_i64(*v)),
            ConstValue::Fixed(d) => Some(d.clone()),
            _ => None,
        }
    }
}

/// Every constant of the program, by module and name.
#[derive(Clone, Debug, Default)]
pub struct Consts {
    values: BTreeMap<(String, String), ConstValue>,
}

impl Consts {
    pub fn get(&self, module: &str, name: &str) -> Option<&ConstValue> {
        self.values.get(&(module.to_owned(), name.to_owned()))
    }

    fn set(&mut self, module: &str, name: &str, value: ConstValue) {
        self.values
            .insert((module.to_owned(), name.to_owned()), value);
    }
}

/// Evaluate every constant in the program.
///
/// Modules come in dependency order from the loader, and declarations within a module
/// are in source order with declaration-before-use already checked, so one pass in that
/// order is enough: a constant's operands are always evaluated by the time it is.
pub fn evaluate(loaded: &Loaded, diags: &mut Diagnostics) -> Consts {
    let mut consts = Consts::default();
    for m in &loaded.modules {
        let Some(program) = &m.program else { continue };
        for decl in &program.decls {
            match &decl.kind {
                DeclKind::Const { name, value } => {
                    let mut ev = Evaluator {
                        module: &m.name,
                        consts: &consts,
                        scale_of: &|_| None,
                        hides_scale_of: declares_scale_of(program),
                        diags,
                    };
                    if let Some(v) = ev.expr(value) {
                        consts.set(&m.name, &name.text, v);
                    }
                }
                DeclKind::Enum { names } => {
                    // "`enum A, B, C;` declares the `int` constants 0, 1 and 2 in
                    // order" [4].
                    for (i, name) in names.iter().enumerate() {
                        consts.set(&m.name, &name.text, ConstValue::Int(i as i64));
                    }
                }
                _ => {}
            }
        }
    }
    consts
}

/// Evaluate one expression in the context of a module's constants.
pub fn evaluate_expr(
    module: &str,
    consts: &Consts,
    expr: &Expr,
    diags: &mut Diagnostics,
) -> Option<ConstValue> {
    evaluate_expr_with(module, consts, expr, &|_| None, diags)
}

/// Evaluate one expression, with a way to fold `scaleOf`.
///
/// `scaleOf(x)` is the one call that folds, and amendment A-004 is the reason rather
/// than an exception to it: A-004 rejects calls because "a constant must be determined
/// by the program text alone, and a call's value would come from executing something".
/// `scaleOf(x)` reads `x`'s **type**, which is fixed by the program text and known to
/// the compiler without executing anything — a question about the program, not a call
/// into the library. Both compilers can therefore agree on its value without agreeing
/// about any library code, which was A-004's other reason.
///
/// The hook exists because the scale of a *variable* needs the type graph, which is
/// built **after** this pass (it depends on constants for array sizes and `fixed`
/// precisions, so the dependency cannot run the other way). During the constant pass
/// the hook folds nothing and `scaleOf` of a constant is handled directly below; the
/// checker passes a hook that can answer for any typed expression, which is what makes
/// `rescale(a, scaleOf(b))` work.
pub fn evaluate_expr_with(
    module: &str,
    consts: &Consts,
    expr: &Expr,
    scale_of: &dyn Fn(&Expr) -> Option<u32>,
    diags: &mut Diagnostics,
) -> Option<ConstValue> {
    Evaluator {
        module,
        consts,
        scale_of,
        // The checker resolves names itself before calling the hook, so by the time a
        // `scaleOf` reaches here through `evaluate_expr_with` it is the library's.
        hides_scale_of: false,
        diags,
    }
    .expr(expr)
}

/// Does this module declare a name `scaleOf`, hiding the library's [4.1]?
fn declares_scale_of(program: &crate::ast::Program) -> bool {
    program.decls.iter().any(|d| match &d.kind {
        DeclKind::Const { name, .. } => name.text == "scaleOf",
        DeclKind::Proc { name, .. } => name.text == "scaleOf",
        DeclKind::Type { name, .. } => name.text == "scaleOf",
        DeclKind::Enum { names } => names.iter().any(|n| n.text == "scaleOf"),
        _ => false,
    })
}

struct Evaluator<'a, 'd> {
    module: &'a str,
    consts: &'a Consts,
    /// See `evaluate_expr_with`.
    scale_of: &'a dyn Fn(&Expr) -> Option<u32>,
    /// Whether this module declares its own `scaleOf`, which hides the library's
    /// [4.1]. `scaleOf` is not on the unhidable list, so a module may take the name,
    /// and then a call of it is an ordinary call and A-004 applies.
    hides_scale_of: bool,
    diags: &'d mut Diagnostics,
}

impl Evaluator<'_, '_> {
    /// Is this call the library's `scaleOf`?
    ///
    /// `scaleOf` is not on [4.1]'s unhidable list, so a module's own declaration of the
    /// name wins and the call is an ordinary one. `std::scaleOf` always reaches the
    /// library's, which is what the unqualified form cannot do once hidden.
    fn is_scale_of(&self, call: &Call) -> bool {
        if call.callee.name.text != "scaleOf" {
            return false;
        }
        match &call.callee.module {
            Some(m) => m.text == "std",
            None => !self.hides_scale_of,
        }
    }

    /// Fold `scaleOf(x)`: "the scale of the `fixed` expression `x`, as a constant
    /// `int`" [9.5].
    fn scale_of_call(&mut self, call: &Call) -> Option<ConstValue> {
        if call.args.len() != 1 {
            self.error(
                call.span,
                format!(
                    "`scaleOf(x)` takes one argument, and this call has {} [9.5]",
                    call.args.len()
                ),
            );
            return None;
        }
        let arg = &call.args[0];
        // The type hook first: it answers for a variable, which constant evaluation
        // cannot, and it answers for a literal too, so asking it first keeps the two
        // paths from disagreeing.
        if let Some(scale) = (self.scale_of)(arg) {
            return Some(ConstValue::Int(i64::from(scale)));
        }
        // No type graph (the constant pass): a constant argument still has a scale.
        match self.expr(arg)? {
            ConstValue::Fixed(d) => Some(ConstValue::Int(i64::from(d.scale()))),
            // "`int` behaves as a `fixed` of scale 0" [7.4].
            ConstValue::Int(_) => Some(ConstValue::Int(0)),
            other => {
                self.error(
                    arg.span,
                    format!(
                        "`scaleOf` takes a number, and this is {} [9.5]",
                        other.describe()
                    ),
                );
                None
            }
        }
    }

    fn expr(&mut self, e: &Expr) -> Option<ConstValue> {
        match &e.kind {
            ExprKind::Int { value } => Some(ConstValue::Int(*value)),
            ExprKind::Fixed { digits, scale } => Decimal::from_digits(digits, *scale, false)
                .map(ConstValue::Fixed)
                .or_else(|| {
                    self.error(e.span, "this `fixed` literal is not a number");
                    None
                }),
            ExprKind::Bool(b) => Some(ConstValue::Bool(*b)),
            ExprKind::Char(c) => Some(ConstValue::Char(*c)),
            ExprKind::Paren(inner) => self.expr(inner),
            ExprKind::Not(inner) => match self.expr(inner)? {
                ConstValue::Bool(b) => Some(ConstValue::Bool(!b)),
                other => {
                    self.error(
                        inner.span,
                        format!("`not` needs a `bool`, and this is {}", other.describe()),
                    );
                    None
                }
            },
            ExprKind::Negate(inner) => match self.expr(inner)? {
                ConstValue::Int(v) => match v.checked_neg() {
                    Some(n) => Some(ConstValue::Int(n)),
                    None => {
                        self.error(e.span, "this negation is out of range for an `int`");
                        None
                    }
                },
                ConstValue::Fixed(d) => Some(ConstValue::Fixed(d.negated())),
                other => {
                    self.error(
                        inner.span,
                        format!("`_` needs a number, and this is {}", other.describe()),
                    );
                    None
                }
            },
            ExprKind::Binary { op, left, right } => {
                let l = self.expr(left)?;
                let r = self.expr(right)?;
                self.binary(*op, &l, &r, e.span, left.span, right.span)
            }
            ExprKind::Designator(d) => self.designator(d),
            ExprKind::Call { call, .. } => {
                // `scaleOf(x)` is "the scale of the `fixed` expression `x`, as a
                // constant `int`" [9.5] — a query about the program's text, not a call
                // into the library. See `evaluate_expr_with` for why this is A-004's
                // reasoning rather than an exception to it.
                if self.is_scale_of(call) {
                    return self.scale_of_call(call);
                }
                self.error(
                    call.span,
                    "a constant expression cannot call a procedure: a constant must be \
                     determined by the program text alone, and a call's value would \
                     come from executing something (amendment A-004)",
                );
                None
            }
            ExprKind::Nil => {
                // `nil` is a reference, and a constant holds a value.
                self.error(e.span, "`nil` is not a constant: a constant is a value [4]");
                None
            }
            ExprKind::Str(_) => {
                // A string literal is "a new, mutable `String` each time it is
                // evaluated" [3.4], so it cannot be a compile-time value.
                self.error(
                    e.span,
                    "a string literal is a new array each time it is evaluated, so it \
                     cannot be a constant [3.4]",
                );
                None
            }
            ExprKind::New(_) | ExprKind::NewArray { .. } => {
                self.error(
                    e.span,
                    "`new` creates an object at run time, so it is not a constant",
                );
                None
            }
        }
    }

    /// A named constant, which may be qualified.
    fn designator(&mut self, d: &Designator) -> Option<ConstValue> {
        if !d.selectors.is_empty() {
            self.error(
                d.span,
                "a constant expression cannot index or select a field: there is no \
                 object to read at compile time",
            );
            return None;
        }
        let module = d
            .base
            .module
            .as_ref()
            .map(|m| m.text.as_str())
            .unwrap_or(self.module);
        match self.consts.get(module, &d.base.name.text) {
            Some(v) => Some(v.clone()),
            None => {
                // Resolution has already reported an undeclared name, so this is a
                // name that exists but is not a constant.
                self.error(d.span, format!("`{}` is not a constant", d.base.name.text));
                None
            }
        }
    }

    fn binary(
        &mut self,
        op: BinOp,
        l: &ConstValue,
        r: &ConstValue,
        whole: Span,
        left: Span,
        right: Span,
    ) -> Option<ConstValue> {
        use BinOp::*;
        match op {
            And | Or => {
                let (a, b) = match (l, r) {
                    (ConstValue::Bool(a), ConstValue::Bool(b)) => (*a, *b),
                    _ => {
                        self.error(whole, format!("`{}` needs two `bool` values", op.text()));
                        return None;
                    }
                };
                Some(ConstValue::Bool(if op == And { a && b } else { a || b }))
            }
            Equal => self.equality(l, r, whole),
            Less | LessEqual | Greater | GreaterEqual => self.ordering(op, l, r, whole),
            Identical => {
                // [7.1]: `~` is defined only on references, mailboxes and views.
                self.error(
                    whole,
                    "`~` compares references, so it is not a constant [7.1]",
                );
                None
            }
            Add | Subtract | Multiply => self.arithmetic(op, l, r, whole, left, right),
            Divide => self.divide(l, r, whole, left, right),
            Div | Mod => self.int_division(op, l, r, whole, left, right),
        }
    }

    fn equality(&mut self, l: &ConstValue, r: &ConstValue, whole: Span) -> Option<ConstValue> {
        // [7.1]: `=` is defined on `int`, `bool`, `char` and `fixed`.
        match (l, r) {
            (ConstValue::Bool(a), ConstValue::Bool(b)) => Some(ConstValue::Bool(a == b)),
            (ConstValue::Char(a), ConstValue::Char(b)) => Some(ConstValue::Bool(a == b)),
            _ => match (l.as_decimal(), r.as_decimal()) {
                // Comparison is by value, so `1v5 = 1v50` [7.4].
                (Some(a), Some(b)) => Some(ConstValue::Bool(a.compare(&b).is_eq())),
                _ => {
                    self.error(
                        whole,
                        format!("`=` cannot compare {} with {}", l.describe(), r.describe()),
                    );
                    None
                }
            },
        }
    }

    fn ordering(
        &mut self,
        op: BinOp,
        l: &ConstValue,
        r: &ConstValue,
        whole: Span,
    ) -> Option<ConstValue> {
        let order = match (l, r) {
            (ConstValue::Char(a), ConstValue::Char(b)) => a.cmp(b),
            _ => match (l.as_decimal(), r.as_decimal()) {
                (Some(a), Some(b)) => a.compare(&b),
                _ => {
                    self.error(
                        whole,
                        format!(
                            "`{}` cannot compare {} with {}",
                            op.text(),
                            l.describe(),
                            r.describe()
                        ),
                    );
                    return None;
                }
            },
        };
        Some(ConstValue::Bool(match op {
            BinOp::Less => order.is_lt(),
            BinOp::LessEqual => order.is_le(),
            BinOp::Greater => order.is_gt(),
            BinOp::GreaterEqual => order.is_ge(),
            _ => unreachable!("only the four orderings reach here"),
        }))
    }

    fn arithmetic(
        &mut self,
        op: BinOp,
        l: &ConstValue,
        r: &ConstValue,
        whole: Span,
        left: Span,
        right: Span,
    ) -> Option<ConstValue> {
        // Two `int`s stay `int`, with the checked arithmetic of [7.3].
        if let (ConstValue::Int(a), ConstValue::Int(b)) = (l, r) {
            let result = match op {
                BinOp::Add => a.checked_add(*b),
                BinOp::Subtract => a.checked_sub(*b),
                BinOp::Multiply => a.checked_mul(*b),
                _ => unreachable!(),
            };
            return match result {
                Some(v) => Some(ConstValue::Int(v)),
                None => {
                    self.error(
                        whole,
                        format!(
                            "this `{}` is out of range for an `int`, which would raise \
                             `Overflow` [7.3]",
                            op.text()
                        ),
                    );
                    None
                }
            };
        }
        let (Some(a), Some(b)) = (l.as_decimal(), r.as_decimal()) else {
            self.error(
                if l.as_decimal().is_none() {
                    left
                } else {
                    right
                },
                format!(
                    "`{}` needs numbers, and this is {}",
                    op.text(),
                    if l.as_decimal().is_none() {
                        l.describe()
                    } else {
                        r.describe()
                    }
                ),
            );
            return None;
        };
        // Exact, with the scale rules of [7.4].
        Some(ConstValue::Fixed(match op {
            BinOp::Add => a.add(&b),
            BinOp::Subtract => a.sub(&b),
            BinOp::Multiply => a.mul(&b),
            _ => unreachable!(),
        }))
    }

    fn divide(
        &mut self,
        l: &ConstValue,
        r: &ConstValue,
        whole: Span,
        left: Span,
        right: Span,
    ) -> Option<ConstValue> {
        // [7.4]: "`/` with two `int` operands is a compile error; use `div`."
        if matches!((l, r), (ConstValue::Int(_), ConstValue::Int(_))) {
            self.error(
                whole,
                "`/` with two `int` operands is a compile error; use `div` [7.4]",
            );
            return None;
        }
        let (Some(a), Some(b)) = (l.as_decimal(), r.as_decimal()) else {
            self.error(
                if l.as_decimal().is_none() {
                    left
                } else {
                    right
                },
                "`/` needs numbers",
            );
            return None;
        };
        // "Division `/` gives the quotient at the sum of the two scales" [7.4].
        let scale = a.scale() + b.scale();
        let Some((value, lost)) = a.divide(&b, scale, Rounding::HalfAway) else {
            self.error(
                right,
                "this divisor is zero, which would raise `DivideByZero` [7.5]",
            );
            return None;
        };
        if lost {
            // A division is a rounding step, and a constant has no `rounded` to say
            // otherwise [7.4].
            self.error(
                whole,
                format!(
                    "this division is not exact at scale {scale}, which would raise \
                     `LostPrecision`; a constant cannot say `rounded`, so write the \
                     value out or use `divide(a, b, k, mode)` [7.4]"
                ),
            );
            return None;
        }
        Some(ConstValue::Fixed(value))
    }

    fn int_division(
        &mut self,
        op: BinOp,
        l: &ConstValue,
        r: &ConstValue,
        whole: Span,
        left: Span,
        right: Span,
    ) -> Option<ConstValue> {
        let (ConstValue::Int(a), ConstValue::Int(b)) = (l, r) else {
            self.error(
                if l.as_int().is_none() { left } else { right },
                format!("`{}` needs two `int` values [7.3]", op.text()),
            );
            return None;
        };
        if *b == 0 {
            self.error(
                right,
                "this divisor is zero, which would raise `DivideByZero` [7.5]",
            );
            return None;
        }
        // [7.3]: `div` and `mod` are Euclidean, so the remainder is never negative.
        let (q, m) = euclidean(*a, *b);
        let value = if op == BinOp::Div { q } else { m };
        match value {
            Some(v) => Some(ConstValue::Int(v)),
            None => {
                self.error(
                    whole,
                    format!(
                        "this `{}` is out of range for an `int`, which would raise \
                         `Overflow` [7.3]",
                        op.text()
                    ),
                );
                None
            }
        }
    }

    fn error(&mut self, span: Span, message: impl Into<String>) {
        self.diags.error(span, message);
    }
}

/// Euclidean division [7.3]: the remainder is never negative.
///
/// Returns `(quotient, remainder)`. Only the *quotient* can overflow, at
/// `i64::MIN div _1`, where the true quotient is 2^63 and has no `int`. The remainder
/// there is 0 and is perfectly representable, so reporting `Overflow` for
/// `_9223372036854775808 mod _1` would reject a program the language allows.
fn euclidean(a: i64, b: i64) -> (Option<i64>, Option<i64>) {
    // Rust's `checked_rem_euclid` also returns `None` for `(i64::MIN, -1)`, mirroring
    // its division, but the Euclidean remainder is 0 there: the definition requires
    // `0 <= r < |b|`, and `|b|` is 1. A caller has already rejected a zero divisor.
    let remainder = if b == -1 {
        Some(0)
    } else {
        a.checked_rem_euclid(b)
    };
    (a.checked_div_euclid(b), remainder)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alm_core::diag::SourceMap;

    /// Evaluate `const Value is <expr>;` and return the value or the diagnostics.
    fn eval(expr: &str) -> Result<ConstValue, Vec<String>> {
        eval_source(&format!("const Value is {expr};\n"))
    }

    fn eval_source(source: &str) -> Result<ConstValue, Vec<String>> {
        let dir = std::env::temp_dir().join(format!(
            "almc0-consts-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a writable temporary directory");
        std::fs::write(dir.join("Main.alm"), source).expect("writable");
        let mut sources = SourceMap::new();
        let mut diags = Diagnostics::new();
        let loaded = crate::load::load(&dir.join("Main.alm"), &[], None, &mut sources, &mut diags);
        assert!(
            !diags.has_errors(),
            "the test source must parse: {:?}",
            diags
                .items()
                .iter()
                .map(|d| d.render(&sources))
                .collect::<Vec<_>>()
        );
        let consts = evaluate(&loaded, &mut diags);
        let _ = std::fs::remove_dir_all(&dir);
        if diags.has_errors() {
            return Err(diags.items().iter().map(|d| d.render(&sources)).collect());
        }
        Ok(consts
            .get("Main", "Value")
            .cloned()
            .expect("Value was evaluated"))
    }

    fn int(expr: &str) -> i64 {
        match eval(expr) {
            Ok(ConstValue::Int(v)) => v,
            other => panic!("{expr} should be an int, got {other:?}"),
        }
    }

    fn fixed(expr: &str) -> String {
        match eval(expr) {
            Ok(ConstValue::Fixed(d)) => d.to_text(),
            other => panic!("{expr} should be a fixed value, got {other:?}"),
        }
    }

    fn fails(expr: &str, wanted: &str) {
        match eval(expr) {
            Err(d) => assert!(
                d.iter().any(|x| x.contains(wanted)),
                "{expr}: expected {wanted:?}, got {d:#?}"
            ),
            Ok(v) => panic!("{expr} should have been rejected, gave {v:?}"),
        }
    }

    #[test]
    fn scale_of_is_the_one_call_that_folds() {
        // [9.5] makes `scaleOf(x)` "the scale of the `fixed` expression `x`, as a
        // constant `int`". Amendment A-004 is the *reason* it may fold rather than an
        // exception to it: A-004 rejects calls because a call's value "would come from
        // executing something", and `scaleOf` reads `x`'s type, which the program text
        // fixes. QUESTIONS.md §8.
        assert_eq!(int("scaleOf(1v50)"), 2);
        assert_eq!(int("scaleOf(1v5000)"), 4);
        // "`int` behaves as a `fixed` of scale 0" [7.4].
        assert_eq!(int("scaleOf(7)"), 0);
        // It is a value, so it composes.
        assert_eq!(int("scaleOf(1v50) + 1"), 3);
        // `std::` reaches the library's whatever a module declares [4.1].
        assert_eq!(int("std::scaleOf(1v500)"), 3);

        // Arity is checked here too, since this is where the call is consumed.
        fails("scaleOf(1v50, 2)", "takes one argument");
        fails("scaleOf(true)", "takes a number");

        // Every *other* call is still rejected, which is the rule A-004 states.
        fails("power(2, 10)", "cannot call a procedure");
        fails("power(2, 10)", "A-004");
        fails("strFixed(\"1.5\", 2)", "A-004");

        // A module that declares its own `scaleOf` hides the library's [4.1] — it is not
        // on the unhidable list — and then the call is an ordinary one.
        let source = "proc scaleOf(x: int): int\nbegin\n  return 1;\nend;\n\
                      const Places is scaleOf(1);\n";
        match eval_source(source) {
            Err(d) => assert!(d.iter().any(|x| x.contains("A-004")), "{d:#?}"),
            Ok(v) => panic!("a declared `scaleOf` hides the library's, got {v:?}"),
        }
    }

    #[test]
    fn integer_arithmetic_is_checked() {
        assert_eq!(int("1 + 2 * 3"), 7);
        assert_eq!(int("(1 + 2) * 3"), 9);
        assert_eq!(int("_5 + 2"), -3);
        assert_eq!(int("9223372036854775807"), i64::MAX);
        assert_eq!(int("_9223372036854775808"), i64::MIN);
        // [7.3]: arithmetic overflow is an error, so a constant that would overflow is
        // rejected at compile time rather than wrapping.
        fails("9223372036854775807 + 1", "out of range for an `int`");
        fails("9223372036854775807 * 2", "out of range for an `int`");
        fails("_9223372036854775808 - 1", "out of range for an `int`");
    }

    #[test]
    fn div_and_mod_are_euclidean() {
        // [7.3]: "`div`/`mod` are Euclidean", so the remainder is never negative.
        assert_eq!(int("7 div 2"), 3);
        assert_eq!(int("7 mod 2"), 1);
        assert_eq!(int("_7 div 2"), -4);
        assert_eq!(int("_7 mod 2"), 1);
        assert_eq!(int("7 div _2"), -3);
        assert_eq!(int("7 mod _2"), 1);
        fails("1 div 0", "would raise `DivideByZero`");
        fails("1 mod 0", "would raise `DivideByZero`");
        // `i64::MIN div _1` has no `int` quotient, but its remainder is 0 [7.3].
        fails("_9223372036854775808 div _1", "out of range for an `int`");
        assert_eq!(int("_9223372036854775808 mod _1"), 0);
    }

    #[test]
    fn slash_on_two_ints_is_a_compile_error() {
        // [7.4]: "`/` with two `int` operands is a compile error; use `div`."
        fails("6 / 2", "use `div`");
    }

    #[test]
    fn fixed_arithmetic_follows_the_scale_rules() {
        // Add and subtract take the larger scale; multiply adds them [7.4].
        assert_eq!(fixed("0v10 + 0v20"), "0.30");
        assert_eq!(fixed("1v5 + 2v25"), "3.75");
        assert_eq!(fixed("1v50 * 2v000"), "3.00000");
        // An `int` acts as a `fixed` of scale 0 [7.4].
        assert_eq!(fixed("1v50 + 2"), "3.50");
        assert_eq!(fixed("2 * 1v5"), "3.0");
        // Division gives the sum of the scales, when it is exact.
        assert_eq!(fixed("6v00 / 2v00"), "3.0000");
        assert_eq!(fixed("1v00 / 4v00"), "0.2500");
    }

    #[test]
    fn an_inexact_constant_division_is_rejected() {
        // A division is a rounding step, and a constant has no `rounded` to permit the
        // loss [7.4], so this would raise `LostPrecision` and cannot be folded.
        fails("1v00 / 3v00", "would raise `LostPrecision`");
        fails("1v0 / 0v0", "would raise `DivideByZero`");
    }

    #[test]
    fn comparisons_and_logic() {
        assert_eq!(eval("1 < 2"), Ok(ConstValue::Bool(true)));
        assert_eq!(
            eval("1v5 = 1v50"),
            Ok(ConstValue::Bool(true)),
            "by value [7.4]"
        );
        assert_eq!(eval("'a' < 'b'"), Ok(ConstValue::Bool(true)));
        assert_eq!(eval("true and false"), Ok(ConstValue::Bool(false)));
        assert_eq!(eval("true or false"), Ok(ConstValue::Bool(true)));
        assert_eq!(eval("not true"), Ok(ConstValue::Bool(false)));
        assert_eq!(
            eval("not 1 = 2"),
            Ok(ConstValue::Bool(true)),
            "`not` is looser [2]"
        );
        fails("true and 1", "needs two `bool` values");
        fails("not 1", "needs a `bool`");
        fails("'a' = 1", "cannot compare");
    }

    #[test]
    fn a_constant_may_name_an_earlier_constant_or_an_enum_name() {
        assert_eq!(
            eval_source("const Size is 10;\nconst Value is Size * 2;\n"),
            Ok(ConstValue::Int(20))
        );
        // "`enum A, B, C;` declares the `int` constants 0, 1 and 2 in order" [4].
        assert_eq!(
            eval_source("enum Get, Put, Delete;\nconst Value is Delete;\n"),
            Ok(ConstValue::Int(2))
        );
        assert_eq!(
            eval_source("enum Get, Put;\nconst Value is Get;\n"),
            Ok(ConstValue::Int(0))
        );
    }

    #[test]
    fn what_is_not_a_constant() {
        fails("f(1)", "cannot call a procedure");
        fails("nil", "`nil` is not a constant");
        fails("\"text\"", "new array each time");
        fails("new(Node)", "not a constant");
        // A name that exists but is not a constant.
        match eval_source("type T is int;\nconst Value is T;\n") {
            Err(d) => assert!(d.iter().any(|x| x.contains("is not a constant")), "{d:#?}"),
            Ok(v) => panic!("a type is not a constant, got {v:?}"),
        }
    }

    #[test]
    fn a_constant_of_another_module() {
        let dir = std::env::temp_dir().join(format!(
            "almc0-consts-cross-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("writable");
        std::fs::write(
            dir.join("Main.alm"),
            "import Limits;\nconst Value is Limits::Max * 2;\nproc start()\nbegin\nend;\n",
        )
        .expect("writable");
        std::fs::write(dir.join("Limits.alm"), "const Max is 50;\n").expect("writable");
        let mut sources = SourceMap::new();
        let mut diags = Diagnostics::new();
        let loaded = crate::load::load(&dir.join("Main.alm"), &[], None, &mut sources, &mut diags);
        assert!(!diags.has_errors());
        let consts = evaluate(&loaded, &mut diags);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            !diags.has_errors(),
            "{:?}",
            diags
                .items()
                .iter()
                .map(|d| d.render(&sources))
                .collect::<Vec<_>>()
        );
        // The loader puts imports first, so `Limits::Max` is evaluated before it is
        // named — which is why one pass in that order is enough.
        assert_eq!(consts.get("Main", "Value"), Some(&ConstValue::Int(100)));
        assert_eq!(consts.get("Limits", "Max"), Some(&ConstValue::Int(50)));
    }

    #[test]
    fn euclidean_handles_the_min_int_case() {
        // `i64::MIN div _1` has no `i64` result [7.3].
        assert_eq!(euclidean(7, 2), (Some(3), Some(1)));
        assert_eq!(euclidean(-7, 2), (Some(-4), Some(1)));
        // Only the quotient overflows here: the remainder is 0, so `mod` is fine.
        assert_eq!(euclidean(i64::MIN, -1), (None, Some(0)));
    }
}
