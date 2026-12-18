//! Type checking, part one: designators, operands and conditions.
//!
//! What this part decides, using the type graph:
//!
//! - the type of a designator — a variable, then its index and field selectors [10] —
//!   which is where the field rules of [4.1] finally bite: "a private field can be read
//!   and assigned only in the module that declares the record type, and a use anywhere
//!   else is a compile error";
//! - that `=` is used only on types that have it, and `~` only on references,
//!   mailboxes and views [7.1], with a note saying *which* part of a record stops `=`
//!   working;
//! - that `and`, `or`, `not` and the conditions of `if`, `elsif` and `while` are
//!   `bool`.
//!
//! - the tag rules of [7.4]: `+`, `-` and the comparisons take two values with the
//!   same tag or one tagged and one untagged, every other operation gives an untagged
//!   result, and two different tags are a compile error;
//! - what may be assigned to what: that the target is a variable at all, that a named
//!   type takes its own name or no name (amendment A-005, which generalises the tag
//!   rule), that `nil` goes only where a `nil` is the zero value [3.3], and that
//!   `rounded` is written only on an assignment of a number [7.4].
//!
//! What it does not do yet: calls and their arguments [7.2], and the rounding-step set
//! with its single-rounding rule [7.4]. Those are the next slices, and until they land
//! an expression whose type this part cannot determine is `Unknown`, which silences
//! everything downstream of it rather than guessing.
//!
//! The library's procedures are the main source of `Unknown`: `std` has no source to
//! read a signature from, and [9] makes sixteen of its names polymorphic built-ins that
//! the compiler checks specially — a separate Phase 2 item. So a call to `len(a)` has
//! an unknown result here, deliberately, rather than a wrong one.

use std::collections::BTreeMap;

use alm_core::diag::{Diagnostic, Diagnostics};
use alm_core::span::Span;

use crate::ast::*;
use crate::library;
use crate::load::Loaded;
use crate::resolve::{SymbolKind, Symbols};
use crate::rounding;
use crate::types::{TypeId, TypeKind, Types};

/// What kind of number a value is, for the arithmetic rules of [7.4].
///
/// An `int` "acts as a `fixed` of scale 0 when mixed with fixed values", so the two
/// live in one enum.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Num {
    Int,
    /// A decimal of this scale. **No precision**, deliberately: "intermediate results
    /// of `+`, `-` and `*` are exact however many digits they need; only an assignment
    /// to a variable of a declared `fixed(p, s)` type is range-checked" [7.4]. An
    /// intermediate therefore has no `p`, and inventing one would either reject a legal
    /// expression or claim a bound the language does not have.
    Fixed {
        scale: u32,
    },
}

impl Num {
    /// The scale, with an `int` counting as 0 [7.4].
    const fn scale(self) -> u32 {
        match self {
            Num::Int => 0,
            Num::Fixed { scale } => scale,
        }
    }

    const fn describe(self) -> &'static str {
        match self {
            Num::Int => "an `int`",
            Num::Fixed { .. } => "a `fixed` value",
        }
    }
}

/// A number together with its tag [7.4].
///
/// The tag is the *declared type* the value carries, as a type id, so that two tags
/// are the same tag exactly when they are the same declared type [3.5]. A literal, and
/// the result of any operation other than `+`, `-` and `_`, has no tag.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NumVal {
    pub num: Num,
    pub tag: Option<TypeId>,
}

impl NumVal {
    const fn untagged(num: Num) -> Self {
        Self { num, tag: None }
    }

    const fn scale(self) -> u32 {
        self.num.scale()
    }
}

/// The type of an expression, or `Unknown` when this part cannot say.
///
/// `Unknown` is not an error: it means "not determined yet", and every check treats it
/// as acceptable so that one unfinished area does not produce a cascade of complaints
/// about correct code.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Typed {
    Known(TypeId),
    /// A number with no declared type: a literal, or the result of arithmetic, with
    /// its scale and its tag [7.4].
    Number(NumVal),
    /// `nil`, which "has no type of its own: it is a value of every reference type"
    /// [3.3]. What it may be assigned to, or compared with, is decided by the other
    /// side.
    Nil,
    Unknown,
}

impl Typed {
    fn id(self) -> Option<TypeId> {
        match self {
            Typed::Known(id) => Some(id),
            Typed::Number(_) | Typed::Nil | Typed::Unknown => None,
        }
    }

    const fn number(num: Num) -> Self {
        Typed::Number(NumVal::untagged(num))
    }
}

/// Check every module. Reports into `diags`; returns nothing, because nothing
/// downstream needs the results until lowering.
pub fn check(
    loaded: &Loaded,
    symbols: &Symbols,
    types: &Types,
    consts: &crate::consts::Consts,
    options: &alm_core::options::Options,
    diags: &mut Diagnostics,
) {
    for m in &loaded.modules {
        let Some(program) = &m.program else { continue };
        for decl in &program.decls {
            if let DeclKind::Proc { params, body, .. } = &decl.kind {
                let mut locals: BTreeMap<String, TypeId> = BTreeMap::new();
                let mut builder = crate::types::Lookup {
                    module: &m.name,
                    types,
                    consts,
                };
                for p in params {
                    if let ParamType::Value(t) = &p.ty
                        && let Some(id) = builder.resolve(t)
                    {
                        locals.insert(p.name.text.clone(), id);
                    }
                }
                for v in &body.vars {
                    if let Some(id) = builder.resolve(&v.ty) {
                        locals.insert(v.name.text.clone(), id);
                    }
                }
                let mut c = Checker {
                    module: &m.name,
                    symbols,
                    types,
                    consts,
                    options,
                    locals,
                    diags,
                };
                for s in &body.body {
                    c.stmt(s);
                }
            }
        }
    }
}

struct Checker<'a, 'd> {
    module: &'a str,
    symbols: &'a Symbols,
    types: &'a Types,
    consts: &'a crate::consts::Consts,
    options: &'a alm_core::options::Options,
    /// Parameters and locals of the procedure being checked.
    locals: BTreeMap<String, TypeId>,
    diags: &'d mut Diagnostics,
}

impl Checker<'_, '_> {
    fn stmt(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Assign {
                target,
                value,
                rounded,
            } => {
                let into = self.designator(target);
                let from = self.expr(value);
                if self.is_variable(target) {
                    self.assign(into, from, *rounded, target.span, value.span);
                }
                if *rounded {
                    self.one_rounding(value);
                }
            }
            StmtKind::Call { call, .. } | StmtKind::Defer { call, .. } => {
                for a in &call.args {
                    self.expr(a);
                }
            }
            StmtKind::If { arms, otherwise } => {
                for (cond, body) in arms {
                    self.condition(cond, "an `if` or `elsif`");
                    for s in body {
                        self.stmt(s);
                    }
                }
                if let Some(body) = otherwise {
                    for s in body {
                        self.stmt(s);
                    }
                }
            }
            StmtKind::While { condition, body } => {
                self.condition(condition, "a `while`");
                for s in body {
                    self.stmt(s);
                }
            }
            StmtKind::Return(Some(e)) => {
                self.expr(e);
            }
            StmtKind::Return(None) | StmtKind::Exit | StmtKind::Next => {}
            StmtKind::Raise(_) => {}
            StmtKind::Try { body, handlers } => {
                for s in body {
                    self.stmt(s);
                }
                for h in handlers {
                    for s in &h.body {
                        self.stmt(s);
                    }
                }
            }
        }
    }

    /// A condition must be `bool` [10]: `if expr then`, `while expr do`.
    fn condition(&mut self, e: &Expr, what: &str) {
        let got = self.expr(e);
        if let Some(id) = got.id()
            && !matches!(self.types.kind(self.types.underlying(id)), TypeKind::Bool)
        {
            self.diags.error(
                e.span,
                format!(
                    "the condition of {what} must be a `bool`, and this is {}",
                    self.types.describe(id)
                ),
            );
        }
    }

    fn expr(&mut self, e: &Expr) -> Typed {
        match &e.kind {
            // A literal's type: `int`, `fixed` of its own scale, `char`, `bool`, and a
            // string literal is a `String`, which is `ref array of char` [3.4, 9].
            // A literal has no tag [7.4], and a `fixed` literal's scale is the digits
            // after `v` [2].
            ExprKind::Int { .. } => Typed::number(Num::Int),
            ExprKind::Fixed { scale, .. } => Typed::number(Num::Fixed { scale: *scale }),
            ExprKind::Char(_) => self.predefined("char"),
            ExprKind::Bool(_) => self.predefined("bool"),
            ExprKind::Str(_) => Typed::Unknown,
            // `nil` has no type of its own: it is a value of every reference type
            // [3.3], so what it may be compared with is decided by the other operand.
            ExprKind::Nil => Typed::Nil,
            ExprKind::Paren(inner) => self.expr(inner),
            ExprKind::Designator(d) => self.designator(d),
            ExprKind::Call { call, selectors } => {
                let result = self.call(call);
                // Selectors on a call result need a result type to select from, which
                // the built-ins above never have (they return numbers and strings), so
                // the check waits for user signatures [6].
                let _ = selectors;
                if selectors.is_empty() {
                    result
                } else {
                    Typed::Unknown
                }
            }
            ExprKind::New(_) | ExprKind::NewArray { .. } => Typed::Unknown,
            ExprKind::Not(inner) => {
                self.condition(inner, "`not`");
                self.predefined("bool")
            }
            // `_` negates a number and changes nothing else [2, 7.4] — including the
            // tag, which it keeps; see amendment A-006.
            ExprKind::Negate(inner) => {
                let inner_type = self.expr(inner);
                match self.numeric(inner_type) {
                    Some(n) => Typed::Number(n),
                    None => {
                        if let Some(id) = inner_type.id() {
                            self.diags.error(
                                inner.span,
                                format!(
                                    "`_` negates a number, and {} is not one [7.4]",
                                    self.types.describe(id)
                                ),
                            );
                        }
                        Typed::Unknown
                    }
                }
            }
            ExprKind::Binary { op, left, right } => self.binary(*op, left, right, e.span),
        }
    }

    fn predefined(&mut self, name: &str) -> Typed {
        // The predefined types are interned first, so they are always present.
        match name {
            "int" => self.find_predefined(TypeKind::Int),
            "bool" => self.find_predefined(TypeKind::Bool),
            "char" => self.find_predefined(TypeKind::Char),
            "byte" => self.find_predefined(TypeKind::Byte),
            _ => Typed::Unknown,
        }
    }

    fn find_predefined(&self, want: TypeKind) -> Typed {
        for i in 0..self.types.len() {
            let id = TypeId(i as u32);
            if *self.types.kind(id) == want {
                return Typed::Known(id);
            }
        }
        Typed::Unknown
    }

    fn binary(&mut self, op: BinOp, left: &Expr, right: &Expr, whole: Span) -> Typed {
        let l = self.expr(left);
        let r = self.expr(right);
        match op {
            BinOp::And | BinOp::Or => {
                self.condition(left, &format!("`{}`", op.text()));
                self.condition(right, &format!("`{}`", op.text()));
                self.predefined("bool")
            }
            BinOp::Equal => {
                self.check_equality(l, r, left, right, whole);
                self.predefined("bool")
            }
            BinOp::Identical => {
                // One mistake, one diagnostic: `a ~ b` on two ints is a single misuse
                // of `~`, not one fault per operand.
                if !self.check_identity(l, left) {
                    self.check_identity(r, right);
                }
                self.predefined("bool")
            }
            BinOp::Less | BinOp::LessEqual | BinOp::Greater | BinOp::GreaterEqual => {
                self.ordering(op, l, r, left, right, whole);
                self.predefined("bool")
            }
            BinOp::Add | BinOp::Subtract | BinOp::Multiply | BinOp::Divide => {
                self.arithmetic(op, l, r, left, right, whole)
            }
            // `div` and `mod` are among the operations that "accept any tags and give
            // an untagged result" [7.4].
            BinOp::Div | BinOp::Mod => {
                self.int_only(op, l, left);
                self.int_only(op, r, right);
                Typed::number(Num::Int)
            }
        }
    }

    /// The numeric view of a type, if it is a number [7.4].
    ///
    /// A variable of a named number type brings its tag with it: the tag is the
    /// declared type, so `var price: Dollars;` reads as a scale-2 number tagged
    /// `Dollars`.
    fn numeric(&self, t: Typed) -> Option<NumVal> {
        match t {
            Typed::Number(n) => Some(n),
            Typed::Nil | Typed::Unknown => None,
            Typed::Known(id) => {
                let num = match self.types.kind(self.types.underlying(id)) {
                    // `byte` mixes with `int` in arithmetic as an `int`; what makes it a
                    // `byte` is the range check on assignment [7.3].
                    TypeKind::Int | TypeKind::Byte => Num::Int,
                    TypeKind::Fixed { scale, .. } => Num::Fixed { scale: *scale },
                    _ => return None,
                };
                Some(NumVal {
                    num,
                    tag: self.types.tag_id(id),
                })
            }
        }
    }

    /// How to name a value in a diagnostic, whatever the checker knows about it.
    fn describe(&self, t: Typed) -> String {
        match t {
            Typed::Known(id) => self.types.describe(id),
            Typed::Number(n) => n.num.describe().to_owned(),
            Typed::Nil => "`nil`".to_owned(),
            Typed::Unknown => "this".to_owned(),
        }
    }

    /// The name of a tag, for a diagnostic.
    fn tag_name(&self, tag: Option<TypeId>) -> String {
        match tag {
            Some(id) => format!("`{}`", self.types.describe(id)),
            None => "untagged".to_owned(),
        }
    }

    /// [7.4]: "`+`, `-` and the comparisons accept two values with the same tag, or
    /// one tagged and one untagged value. Two different tags are a compile error."
    ///
    /// Returns the tag the result carries — "the result of `+` or `-` has the tag, if
    /// there is one" — and reports when the two disagree.
    fn tags_agree(&mut self, op: BinOp, a: NumVal, b: NumVal, whole: Span) -> Option<TypeId> {
        match (a.tag, b.tag) {
            (Some(x), Some(y)) if x != y => {
                self.diags.push(
                    Diagnostic::error(
                        whole,
                        format!(
                            "`{}` accepts two values with the same tag, or one tagged and \
                             one untagged, and these are {} and {} [7.4]",
                            op.text(),
                            self.tag_name(a.tag),
                            self.tag_name(b.tag)
                        ),
                    )
                    .note(
                        whole,
                        "named number types do not mix: convert through an untagged \
                         value if that is what you mean [7.4]"
                            .to_owned(),
                    ),
                );
                None
            }
            (Some(x), _) => Some(x),
            (_, tag) => tag,
        }
    }

    /// Report a side that should be a number but is not. Returns whether it reported.
    fn want_number(&mut self, op: BinOp, side: Typed, expr: &Expr) -> bool {
        if self.numeric(side).is_some() || side == Typed::Unknown {
            return false;
        }
        let described = self.describe(side);
        self.diags.error(
            expr.span,
            format!(
                "`{}` works on numbers, and {described} is not one [7.4]",
                op.text()
            ),
        );
        true
    }

    /// `div` and `mod` take two `int` values [7.3].
    fn int_only(&mut self, op: BinOp, side: Typed, expr: &Expr) {
        match self.numeric(side).map(|n| n.num) {
            Some(Num::Int) | None => {}
            Some(other) => {
                self.diags.error(
                    expr.span,
                    format!(
                        "`{}` takes two `int` values, and this is {} [7.3]; use `/` for \
                         decimal division",
                        op.text(),
                        other.describe()
                    ),
                );
            }
        }
    }

    /// `<` `<=` `>` `>=`: numbers of any scales, or two `char` values.
    fn ordering(&mut self, op: BinOp, l: Typed, r: Typed, left: &Expr, right: &Expr, whole: Span) {
        // Two `char`s order by code point, which [7.1] allows alongside numbers.
        let is_char = |t: Typed, s: &Self| {
            t.id()
                .is_some_and(|id| matches!(s.types.kind(s.types.underlying(id)), TypeKind::Char))
        };
        if is_char(l, self) && is_char(r, self) {
            return;
        }
        if self.want_number(op, l, left) || self.want_number(op, r, right) {
            return;
        }
        // "`+`, `-` and the comparisons accept two values with the same tag" [7.4].
        if let (Some(a), Some(b)) = (self.numeric(l), self.numeric(r)) {
            let _ = self.tags_agree(op, a, b, whole);
        }
    }

    /// `+` `-` `*` `/` and their scale rules [7.4].
    fn arithmetic(
        &mut self,
        op: BinOp,
        l: Typed,
        r: Typed,
        left: &Expr,
        right: &Expr,
        whole: Span,
    ) -> Typed {
        if self.want_number(op, l, left) || self.want_number(op, r, right) {
            return Typed::Unknown;
        }
        let (Some(a), Some(b)) = (self.numeric(l), self.numeric(r)) else {
            return Typed::Unknown;
        };
        match op {
            // "Addition and subtraction are exact, with the larger of the two scales."
            // Two `int`s stay an `int`; an `int` mixed with a `fixed` is scale 0.
            // These two are also the operators that keep a tag [7.4].
            BinOp::Add | BinOp::Subtract => {
                let tag = self.tags_agree(op, a, b, whole);
                let num = if a.num == Num::Int && b.num == Num::Int {
                    Num::Int
                } else {
                    Num::Fixed {
                        scale: a.scale().max(b.scale()),
                    }
                };
                Typed::Number(NumVal { num, tag })
            }
            // "Multiplication is exact, and the scales add." Multiplication is one of
            // the operations that "accept any tags and give an untagged result" [7.4],
            // which is why `fare := total * 1;` compiles — see justification.md §3.
            BinOp::Multiply => {
                if a.num == Num::Int && b.num == Num::Int {
                    Typed::number(Num::Int)
                } else {
                    Typed::number(Num::Fixed {
                        scale: a.scale().saturating_add(b.scale()),
                    })
                }
            }
            // "`/` with two `int` operands is a compile error; use `div`." Otherwise
            // "division `/` gives the quotient at the sum of the two scales".
            BinOp::Divide => {
                if a.num == Num::Int && b.num == Num::Int {
                    self.diags.error(
                        whole,
                        "`/` with two `int` operands is a compile error; use `div` [7.4]",
                    );
                    return Typed::Unknown;
                }
                Typed::number(Num::Fixed {
                    scale: a.scale().saturating_add(b.scale()),
                })
            }
            _ => unreachable!("only the four arithmetic operators reach here"),
        }
    }

    /// `=` "is defined on `int`, `bool`, `char`, `fixed`, and on records and arrays
    /// that contain no references, mailboxes, replies, views, publishers, tasks or
    /// files. It is not defined on those types." [7.1]
    fn check_equality(&mut self, l: Typed, r: Typed, left: &Expr, right: &Expr, whole: Span) {
        // Two numbers compare by value whatever their scales [7.4], so neither the
        // equality blocker nor the same-type rule below applies to them — but the tag
        // rule does, because [7.4] names the comparisons alongside `+` and `-`.
        if let (Some(a), Some(b)) = (self.numeric(l), self.numeric(r)) {
            let _ = self.tags_agree(BinOp::Equal, a, b, whole);
            return;
        }
        // `=` is not defined on references [7.1], and `nil` is one.
        for (side, expr) in [(l, left), (r, right)] {
            if side == Typed::Nil {
                self.diags.push(
                    Diagnostic::error(
                        expr.span,
                        "`=` is not defined on `nil`, which is a reference [7.1]",
                    )
                    .note(
                        whole,
                        "use `~` to ask whether a reference is `nil` [7.1]".to_owned(),
                    ),
                );
                return;
            }
        }
        for (side, expr) in [(l, left), (r, right)] {
            let Some(id) = side.id() else { continue };
            if let Some(blocker) = self.types.equality_blocker(id) {
                let mut d = Diagnostic::error(
                    expr.span,
                    format!("`=` is not defined on {} [7.1]", self.types.describe(id)),
                );
                if blocker != self.types.underlying(id) {
                    // Say which part of the record or array is the problem: the
                    // programmer sees a record name, not the reference inside it.
                    d = d.note(
                        expr.span,
                        format!(
                            "it contains {}, and `=` is not defined on that; compare the \
                             parts, or use a library procedure such as `stringcmp` [7.1]",
                            self.types.describe(blocker)
                        ),
                    );
                } else {
                    d = d.note(
                        expr.span,
                        "use `~` to ask whether two references are the same object [7.1]"
                            .to_owned(),
                    );
                }
                self.diags.push(d);
                return;
            }
        }
        // Both sides must be the same type: identity is by name [3.5].
        if let (Some(a), Some(b)) = (l.id(), r.id())
            && self.types.underlying(a) != self.types.underlying(b)
        {
            self.diags.error(
                whole,
                format!(
                    "`=` compares two values of one type, and these are {} and {} [3.5]",
                    self.types.describe(a),
                    self.types.describe(b)
                ),
            );
        }
    }

    /// `~` "is defined only on references, mailboxes and views (and `nil`)" [7.1].
    /// Returns whether anything was reported.
    fn check_identity(&mut self, side: Typed, expr: &Expr) -> bool {
        let Some(id) = side.id() else { return false };
        if !self.types.has_identity(id) {
            let mut d = Diagnostic::error(
                expr.span,
                format!(
                    "`~` asks whether two references are the same object, and {} is not \
                     a reference, a mailbox or a view [7.1]",
                    self.types.describe(id)
                ),
            );
            if self.types.has_equality(id) {
                d = d.note(expr.span, "use `=` to compare values [7.1]".to_owned());
            }
            self.diags.push(d);
            return true;
        }
        false
    }

    /// The type of a designator: a variable, then its selectors [10].
    fn designator(&mut self, d: &Designator) -> Typed {
        let mut current = self.base(&d.base);
        for selector in &d.selectors {
            current = match selector {
                Selector::Index(e) => {
                    self.expr(e);
                    self.index(current, e.span)
                }
                Selector::Field(name) => self.field(current, name),
            };
        }
        current
    }

    /// The type of the name a designator starts from.
    fn base(&mut self, q: &QIdent) -> Typed {
        if q.module.is_none()
            && let Some(id) = self.locals.get(&q.name.text)
        {
            return Typed::Known(*id);
        }
        let module = q
            .module
            .as_ref()
            .map(|m| m.text.as_str())
            .unwrap_or(self.module);
        if let Some(names) = self.symbols.modules.get(module)
            && let Some(symbol) = names.by_name.get(&q.name.text)
        {
            match symbol.kind {
                // A constant has the type of its value, and no tag: a `const`
                // declaration names no type [4, 7.4].
                SymbolKind::Const => {
                    return match self.consts.get(module, &q.name.text) {
                        Some(crate::consts::ConstValue::Int(_)) => Typed::number(Num::Int),
                        Some(crate::consts::ConstValue::Fixed(d)) => {
                            Typed::number(Num::Fixed { scale: d.scale() })
                        }
                        Some(crate::consts::ConstValue::Bool(_)) => self.predefined("bool"),
                        Some(crate::consts::ConstValue::Char(_)) => self.predefined("char"),
                        // A constant whose expression did not evaluate: already
                        // reported, so say nothing more about it.
                        None => Typed::Unknown,
                    };
                }
                // "`enum A, B, C;` declares the `int` constants 0, 1 and 2" [4.1].
                SymbolKind::EnumName => return Typed::number(Num::Int),
                // Resolution already reports a type used as a value.
                SymbolKind::Type => return Typed::Unknown,
                // A `share` has a declared type, which needs the signature table of
                // the next slice to read; what cannot be done with it is checked by
                // `is_variable` below [4.2].
                _ => return Typed::Unknown,
            }
        }
        // The library's names: `std` has no source, so a signature needs the
        // polymorphic built-in table of a later slice [9].
        let _ = library::lookup(&q.name.text);
        Typed::Unknown
    }

    /// Does this `rounded` assignment round once, as its author probably expects?
    ///
    /// [7.4]'s single rounding applies only when the right-hand side **is** the
    /// rounding step; a step anywhere else rounds at its own scale and the assignment
    /// then rounds again, "which can differ from rounding once". `justification.md` §3
    /// records this as a known weakness of the design, with "make the multi-step case a
    /// compile error" as a candidate that was not adopted. Until that is decided, the
    /// compiler says so rather than either rejecting the statement or staying silent —
    /// see QUESTIONS.md.
    fn one_rounding(&mut self, value: &Expr) {
        let steps = rounding::steps(value, &|c| self.rounding_step(c));
        if steps.is_empty() || rounding::single(value, &|c| self.rounding_step(c)).is_some() {
            return;
        }
        let mut d = Diagnostic::warning(
            value.span,
            format!(
                "this `rounded` assignment rounds {} times: once at each rounding step \
                 on the right-hand side, and again at the assignment [7.4]",
                steps.len() + 1
            ),
        );
        for step in &steps {
            d = d.note(step.span, format!("{} rounds here", step.kind.describe()));
        }
        self.diags.push(
            d.note(
                value.span,
                "[7.4] rounds once only when the right-hand side is a single division, or a \
             single `strFixed`, `divide` or `rescale` call without a mode; split the \
             statement to round once per step deliberately"
                    .to_owned(),
            ),
        );
    }

    /// The library name a call reaches, if it reaches one.
    ///
    /// `std::name` always reaches the library [4.1]; an unqualified name reaches it
    /// unless a local, a parameter or one of the module's own declarations hides it;
    /// any other qualification is another module's.
    fn library_call(&self, q: &QIdent) -> Option<&'static str> {
        match q.module.as_ref().map(|m| m.text.as_str()) {
            Some("std") => {}
            Some(_) => return None,
            None => {
                if self.locals.contains_key(&q.name.text) {
                    return None;
                }
                if self
                    .symbols
                    .modules
                    .get(self.module)
                    .is_some_and(|names| names.by_name.contains_key(&q.name.text))
                {
                    return None;
                }
            }
        }
        library::lookup(&q.name.text).map(|l| l.name)
    }

    /// Is this call a rounding step [7.4]? See `crate::rounding`.
    fn rounding_step(&self, call: &Call) -> Option<rounding::Kind> {
        match (self.library_call(&call.callee)?, call.args.len()) {
            ("strFixed", 2) => Some(rounding::Kind::StrFixed),
            // "A call with a mode rounds as the mode says, never raises
            // `LostPrecision`, and is not affected by `rounded`" [7.4].
            ("divide", 3) => Some(rounding::Kind::Divide),
            ("rescale", 2) => Some(rounding::Kind::Rescale),
            _ => None,
        }
    }

    /// A call: its arguments, and its result type when the compiler knows it.
    ///
    /// [9] makes sixteen library names "polymorphic built-ins checked by the compiler".
    /// The numeric ones are checked here, because [7.4]'s rounding rules are written in
    /// terms of them. The rest — `len`, the task, handle and view calls — and every
    /// user procedure wait for the signature table.
    fn call(&mut self, call: &Call) -> Typed {
        let args: Vec<Typed> = call.args.iter().map(|a| self.expr(a)).collect();
        let Some(name) = self.library_call(&call.callee) else {
            return Typed::Unknown;
        };
        let span = call.span;
        match name {
            // `divide(a, b, k)` and `divide(a, b, k, mode)`: "the quotient of `a` and
            // `b` as a `fixed` of scale `k`, rounded once" [9.5].
            "divide" => {
                if !self.arity(
                    call,
                    &[3, 4],
                    "`divide(a, b, k)`, or four arguments with a rounding mode",
                ) {
                    return Typed::Unknown;
                }
                self.number_arg(call, &args, 0, name);
                self.number_arg(call, &args, 1, name);
                if call.args.len() == 4 {
                    self.rounding_mode(&call.args[3], name);
                }
                self.scale_arg(call, 2, name)
                    .map_or(Typed::Unknown, |k| Typed::number(Num::Fixed { scale: k }))
            }
            // `rescale(x, k)`, `rescale(x, k, mode)` [9.5].
            "rescale" => {
                if !self.arity(
                    call,
                    &[2, 3],
                    "`rescale(x, k)`, or three arguments with a rounding mode",
                ) {
                    return Typed::Unknown;
                }
                self.number_arg(call, &args, 0, name);
                if call.args.len() == 3 {
                    self.rounding_mode(&call.args[2], name);
                }
                self.scale_arg(call, 1, name)
                    .map_or(Typed::Unknown, |k| Typed::number(Num::Fixed { scale: k }))
            }
            // `strFixed(s, k)`: "the number written in `s` as an exact `fixed` of scale
            // `k`, a constant expression" [9.2]. The string argument waits for the
            // library's signatures, since `String` has no declaration to point at yet.
            "strFixed" => {
                if !self.arity(call, &[2], "`strFixed(s, k)`") {
                    return Typed::Unknown;
                }
                self.scale_arg(call, 1, name)
                    .map_or(Typed::Unknown, |k| Typed::number(Num::Fixed { scale: k }))
            }
            // `fromUnits(n, k)`: "the exact `fixed` of scale `k` (a constant) whose
            // value is `n` divided by 10 to the power `k`" [9.5].
            "fromUnits" => {
                if !self.arity(call, &[2], "`fromUnits(n, k)`") {
                    return Typed::Unknown;
                }
                self.int_arg(call, &args, 0, name);
                self.scale_arg(call, 1, name)
                    .map_or(Typed::Unknown, |k| Typed::number(Num::Fixed { scale: k }))
            }
            // `units(x)`, `floor(x)`, `ceiling(x)`, `truncate(x)`, `sign(x)` and
            // `scaleOf(x)` all give an `int` [9.5].
            "units" | "floor" | "ceiling" | "truncate" | "sign" | "scaleOf" => {
                if !self.arity(call, &[1], &format!("`{name}(x)`")) {
                    return Typed::Unknown;
                }
                self.number_arg(call, &args, 0, name);
                Typed::number(Num::Int)
            }
            // `abs(x)`: "on `int` or `fixed`" [9.5], keeping the scale. Untagged, like
            // every operation other than `+`, `-` and `_` [7.4].
            "abs" => {
                if !self.arity(call, &[1], "`abs(x)`") {
                    return Typed::Unknown;
                }
                match self.number_arg(call, &args, 0, name) {
                    Some(n) => Typed::number(n.num),
                    None => Typed::Unknown,
                }
            }
            // `min(a, b)`, `max(a, b)`: "For `fixed` the result has the larger scale of
            // its operands" [9.5].
            "min" | "max" => {
                if !self.arity(call, &[2], &format!("`{name}(a, b)`")) {
                    return Typed::Unknown;
                }
                let a = self.number_arg(call, &args, 0, name);
                let b = self.number_arg(call, &args, 1, name);
                match (a, b) {
                    (Some(a), Some(b)) if a.num == Num::Int && b.num == Num::Int => {
                        Typed::number(Num::Int)
                    }
                    (Some(a), Some(b)) => Typed::number(Num::Fixed {
                        scale: a.scale().max(b.scale()),
                    }),
                    _ => Typed::Unknown,
                }
            }
            // `power(b, e)`: "For an `int` base the result is an `int` ... For a
            // `fixed` base, `e` must be a constant expression; the result is exact, its
            // scale is the scale of `b` times `e`, and `power(b, 0)` is the `int` 1"
            // [9.5].
            "power" => {
                if !self.arity(call, &[2], "`power(b, e)`") {
                    return Typed::Unknown;
                }
                let base = self.number_arg(call, &args, 0, name);
                match base.map(|n| n.num) {
                    Some(Num::Int) => {
                        self.int_arg(call, &args, 1, name);
                        Typed::number(Num::Int)
                    }
                    Some(Num::Fixed { scale }) => {
                        let Some(e) = self.constant_count(&call.args[1], name, "the exponent")
                        else {
                            return Typed::Unknown;
                        };
                        if e == 0 {
                            // "`power(b, 0)` is the `int` 1."
                            return Typed::number(Num::Int);
                        }
                        match u32::try_from(u64::from(scale) * u64::from(e)) {
                            Ok(scale) if u64::from(scale) <= self.options.max_digits => {
                                Typed::number(Num::Fixed { scale })
                            }
                            _ => {
                                let max = self.options.max_digits;
                                self.diags.error(
                                    span,
                                    format!(
                                        "the result of this `power` has a scale of {} \
                                         digits, and this compiler accepts up to {max}; \
                                         raise `--max-digits` if you need more",
                                        u64::from(scale) * u64::from(e)
                                    ),
                                );
                                Typed::Unknown
                            }
                        }
                    }
                    None => Typed::Unknown,
                }
            }
            // Every other library name: its signature is ordinary library code, or one
            // of the task, handle and view built-ins, both of which are later slices.
            _ => Typed::Unknown,
        }
    }

    /// Check a built-in's argument count. `shape` completes "takes ...".
    fn arity(&mut self, call: &Call, allowed: &[usize], shape: &str) -> bool {
        if allowed.contains(&call.args.len()) {
            return true;
        }
        self.diags.error(
            call.span,
            format!(
                "`{}` takes {shape}, and this call has {} [9]",
                call.callee.name.text,
                match call.args.len() {
                    1 => "one argument".to_owned(),
                    n => format!("{n} arguments"),
                }
            ),
        );
        false
    }

    /// An argument that must be a number [7.4].
    fn number_arg(&mut self, call: &Call, args: &[Typed], at: usize, name: &str) -> Option<NumVal> {
        let got = args[at];
        if let Some(n) = self.numeric(got) {
            return Some(n);
        }
        if got != Typed::Unknown {
            self.diags.error(
                call.args[at].span,
                format!(
                    "`{name}` works on numbers, and {} is not one [9.5]",
                    self.describe(got)
                ),
            );
        }
        None
    }

    /// An argument that must be an `int`.
    fn int_arg(&mut self, call: &Call, args: &[Typed], at: usize, name: &str) {
        if let Some(n) = self.number_arg(call, args, at, name)
            && n.num != Num::Int
        {
            self.diags.error(
                call.args[at].span,
                format!("`{name}` takes an `int` here, and this is a `fixed` value [9.5]"),
            );
        }
    }

    /// The `k` of `divide`, `rescale`, `strFixed` and `fromUnits`: "a constant
    /// expression of 0 or more" [7.4].
    fn scale_arg(&mut self, call: &Call, at: usize, name: &str) -> Option<u32> {
        self.constant_count(&call.args[at], name, "the scale")
    }

    /// A constant `int` argument of 0 or more, within this compiler's digit limit.
    fn constant_count(&mut self, e: &Expr, name: &str, what: &str) -> Option<u32> {
        let value = crate::consts::evaluate_expr(self.module, self.consts, e, self.diags)?;
        let Some(n) = value.as_int() else {
            self.diags.error(
                e.span,
                format!(
                    "{what} of `{name}` is a constant `int`, and this is {} [7.4]",
                    value.describe()
                ),
            );
            return None;
        };
        if n < 0 {
            self.diags.error(
                e.span,
                format!("{what} of `{name}` is 0 or more, and this is {n} [7.4]"),
            );
            return None;
        }
        let max = self.options.max_digits;
        if n as u64 > max {
            self.diags.error(
                e.span,
                format!(
                    "{what} of `{name}` asks for {n} digits, and this compiler accepts \
                     up to {max}; raise `--max-digits` if you need more ([7.4] sets no \
                     limit of its own)"
                ),
            );
            return None;
        }
        Some(n as u32)
    }

    /// The mode argument of `divide` or `rescale`: "a constant naming a mode" [7.4].
    fn rounding_mode(&mut self, e: &Expr, name: &str) {
        const MODES: [&str; 6] = [
            "RoundHalfAway",
            "RoundHalfEven",
            "RoundDown",
            "RoundUp",
            "RoundFloor",
            "RoundCeiling",
        ];
        if let ExprKind::Designator(d) = &e.kind
            && d.selectors.is_empty()
            && let Some(reached) = self.library_call(&d.base)
            && MODES.contains(&reached)
        {
            return;
        }
        self.diags.push(
            Diagnostic::error(
                e.span,
                format!("the mode of `{name}` is a constant naming a rounding mode [7.4]"),
            )
            .note(e.span, format!("the modes are {} [9.5]", MODES.join(", "))),
        );
    }

    /// Can this designator be assigned to at all?
    ///
    /// Only a variable can: a parameter, a local, or a field or element reached from
    /// one. [4] has no top-level variables, [4.1] makes a qualified name "never
    /// assigned to", and [4.2] says of a shared value that it "is not a variable and
    /// cannot be assigned to".
    fn is_variable(&mut self, d: &Designator) -> bool {
        let q = &d.base;
        if q.module.is_none() && self.locals.contains_key(&q.name.text) {
            return true;
        }
        let module = q
            .module
            .as_ref()
            .map(|m| m.text.as_str())
            .unwrap_or(self.module);
        let Some(symbol) = self
            .symbols
            .modules
            .get(module)
            .and_then(|names| names.by_name.get(&q.name.text))
        else {
            // Not a name this module has: resolution reported it, or it is a library
            // name, which is never a variable either. Either way, nothing to add.
            return false;
        };
        let (what, rule) = match symbol.kind {
            SymbolKind::Const | SymbolKind::GenericConst => ("a constant", "[4]"),
            SymbolKind::EnumName => ("an enumeration name, which is an `int` constant", "[4.1]"),
            SymbolKind::Share => (
                "a shared value, which is read-only data and not a variable",
                "[4.2]",
            ),
            SymbolKind::Proc | SymbolKind::GenericProc => ("a procedure", "[4]"),
            SymbolKind::Exception => ("an exception", "[5.1]"),
            SymbolKind::Module => ("an imported module's name", "[4.1]"),
            // Resolution reports a type used as a value.
            SymbolKind::Type | SymbolKind::GenericType => return false,
        };
        let span = symbol.span;
        self.diags.push(
            Diagnostic::error(
                d.span,
                format!(
                    "`{}` is {what}, so it cannot be assigned to {rule}",
                    q.name.text
                ),
            )
            .note(span, "declared here".to_owned()),
        );
        false
    }

    /// What may be assigned to what.
    ///
    /// The number rules are [7.4]'s: an untagged value, or one with the same tag, goes
    /// into a variable of a named type; a tagged value goes into an untagged variable;
    /// a tagged value may not go into a variable with a different tag. Amendment A-005
    /// reads that as one rule for every type, numbers included: **the underlying types
    /// must match, and a value that carries a declared name must carry the variable's
    /// own name.** Range and precision are not checked here: [7.4] makes those
    /// `Overflow` and `LostPrecision` at run time, and nothing a legal program writes
    /// is rejected for them.
    fn assign(&mut self, into: Typed, from: Typed, rounded: bool, target: Span, value: Span) {
        let Some(id) = into.id() else { return };
        let target_num = self.numeric(into);
        // "`x := rounded e`" rounds a number [7.4]; on anything else it is meaningless.
        if rounded && target_num.is_none() {
            self.diags.error(
                target,
                format!(
                    "`rounded` rounds a number as it is assigned, and this assigns to {} [7.4]",
                    self.types.describe(id)
                ),
            );
        }
        match (target_num, from) {
            // Two numbers: scales mix freely, tags do not.
            (Some(t), _) if self.numeric(from).is_some() => {
                let v = self.numeric(from).expect("just checked");
                if let (Some(want), Some(got)) = (t.tag, v.tag)
                    && want != got
                {
                    self.diags.push(
                        Diagnostic::error(
                            value,
                            format!(
                                "a value tagged {} cannot be assigned to a variable \
                                 tagged {} [7.4]",
                                self.tag_name(v.tag),
                                self.tag_name(t.tag)
                            ),
                        )
                        .note(
                            target,
                            "named number types do not mix: `+` and `-` take one tag, \
                             and every other operation gives an untagged result [7.4]"
                                .to_owned(),
                        ),
                    );
                }
            }
            // `nil` is "a value of every reference type" [3.3] and of nothing else.
            (_, Typed::Nil) => {
                if self.types.zero(id) != crate::types::Zero::Nil {
                    self.diags.error(
                        value,
                        format!(
                            "`nil` can be assigned only where `nil` is the zero value — a \
                             reference, mailbox, reply, view, publisher, task, `File` or \
                             `Listener` — and this is {} [3.3]",
                            self.types.describe(id)
                        ),
                    );
                }
            }
            // Nothing known about the value: say nothing about it.
            (_, Typed::Unknown) => {}
            // A number into something that is not one.
            (None, Typed::Number(_)) => {
                self.diags.error(
                    value,
                    format!(
                        "{} cannot be assigned to {} [3.5]",
                        self.describe(from),
                        self.types.describe(id)
                    ),
                );
            }
            // A number variable taking something that is not a number.
            (Some(_), Typed::Known(v)) => {
                self.diags.error(
                    value,
                    format!(
                        "{} is not a number, so it cannot be assigned to {} [3.5]",
                        self.types.describe(v),
                        self.types.describe(id)
                    ),
                );
            }
            // Taking a tap: assigning `ref R` to `tap R` is how a tap is made, since
            // there is no operator for it [7.6]. The object is not moved.
            (None, Typed::Known(v)) if self.types.taps_the_same(id, v) => {}
            // The other direction is never allowed: a tap does not own, so it cannot
            // become an owner [7.6].
            (None, Typed::Known(v)) if self.types.taps_the_same(v, id) => {
                self.diags.push(
                    Diagnostic::error(
                        value,
                        format!(
                            "{} cannot be assigned to {}: a `tap` does not own its \
                             object, so it cannot become an owner [7.6]",
                            self.types.describe(v),
                            self.types.describe(id)
                        ),
                    )
                    .note(
                        target,
                        "to hand the object over, move the owning reference; to keep \
                         reaching it without owning it, declare this as a `tap` too"
                            .to_owned(),
                    ),
                );
            }
            // Neither side is a number: the underlying types must match, and a named
            // type takes its own name or no name at all (A-005).
            (None, Typed::Known(v)) => {
                if self.types.underlying(id) != self.types.underlying(v) {
                    self.diags.error(
                        value,
                        format!(
                            "{} cannot be assigned to {}: assignment needs two values of \
                             one type [3.5]",
                            self.types.describe(v),
                            self.types.describe(id)
                        ),
                    );
                } else if let (Some(want), Some(got)) =
                    (self.types.named_id(id), self.types.named_id(v))
                    && want != got
                {
                    self.diags.push(
                        Diagnostic::error(
                            value,
                            format!(
                                "`{}` and `{}` are different declared types, so a value \
                                 of one cannot be assigned to a variable of the other \
                                 [3.5]",
                                self.types.describe(v),
                                self.types.describe(id)
                            ),
                        )
                        .note(
                            value,
                            "they have the same underlying type, but compatibility is by \
                             name [3.5]"
                                .to_owned(),
                        ),
                    );
                }
            }
            (Some(_), Typed::Number(_)) => unreachable!("the numeric arm covers it"),
        }
    }

    /// Indexing: the operand must be an array, and the result is its element type.
    fn index(&mut self, target: Typed, span: Span) -> Typed {
        let Some(id) = target.id() else {
            return Typed::Unknown;
        };
        match self.types.kind(self.types.underlying(id)) {
            TypeKind::Array { element, .. }
            | TypeKind::RefArray(element)
            | TypeKind::TapArray(element) => Typed::Known(*element),
            _ => {
                self.diags.error(
                    span,
                    format!(
                        "{} cannot be indexed: it is not an array",
                        self.types.describe(id)
                    ),
                );
                Typed::Unknown
            }
        }
    }

    /// A field: the record must have it, and a private field is reachable only in the
    /// module that declares the record type [4.1].
    fn field(&mut self, target: Typed, name: &Ident) -> Typed {
        let Some(id) = target.id() else {
            return Typed::Unknown;
        };
        // A `ref R` is followed: `c.value` where `c: ref Cell` reads the record. A
        // `tap R` is followed the same way; the difference is ownership, not reach, and
        // the reach is checked at run time against the generation [7.6].
        let holder = match self.types.kind(self.types.underlying(id)) {
            TypeKind::Ref(inner) | TypeKind::Tap(inner) => self.types.underlying(*inner),
            _ => self.types.underlying(id),
        };
        let TypeKind::Record { module, fields } = self.types.kind(holder) else {
            self.diags.error(
                name.span,
                format!(
                    "{} has no fields: a field is selected from a record [10]",
                    self.types.describe(id)
                ),
            );
            return Typed::Unknown;
        };
        let Some(field) = fields.iter().find(|f| f.name == name.text) else {
            let known: Vec<&str> = fields.iter().map(|f| f.name.as_str()).collect();
            let mut d = Diagnostic::error(
                name.span,
                format!("{} has no field `{}`", self.types.describe(id), name.text),
            );
            if !known.is_empty() {
                d = d.note(name.span, format!("its fields are {}", known.join(", ")));
            }
            self.diags.push(d);
            return Typed::Unknown;
        };
        // [4.1]: "a private field can be read and assigned only in the module that
        // declares the record type, and a use anywhere else is a compile error."
        if field.private && module != self.module {
            self.diags.push(
                Diagnostic::error(
                    name.span,
                    format!(
                        "`{}` is a private field of a record declared in `{module}`, so \
                         it can only be read and assigned there [4.1]",
                        name.text
                    ),
                )
                .note(field.span, "declared `private` here"),
            );
        }
        Typed::Known(field.ty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alm_core::diag::SourceMap;

    /// Run the whole front end over a program and return the diagnostics.
    fn check_modules(files: &[(&str, &str)]) -> Vec<String> {
        let dir = std::env::temp_dir().join(format!(
            "almc0-check-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a writable temporary directory");
        for (name, text) in files {
            std::fs::write(dir.join(name), text).expect("writable");
        }
        let mut sources = SourceMap::new();
        let mut diags = Diagnostics::new();
        let loaded = crate::load::load(&dir.join(files[0].0), &[], &mut sources, &mut diags);
        assert!(
            !diags.has_errors(),
            "the test source must parse: {:?}",
            diags
                .items()
                .iter()
                .map(|d| d.render(&sources))
                .collect::<Vec<_>>()
        );
        let symbols = crate::resolve::resolve(&loaded, &mut diags);
        let consts = crate::consts::evaluate(&loaded, &mut diags);
        let options = alm_core::options::Options::default();
        let types = crate::types::build(&loaded, &consts, &options, &mut diags);
        assert!(
            !diags.has_errors(),
            "the test source must resolve: {:?}",
            diags
                .items()
                .iter()
                .map(|d| d.render(&sources))
                .collect::<Vec<_>>()
        );
        check(&loaded, &symbols, &types, &consts, &options, &mut diags);
        let out = diags.items().iter().map(|d| d.render(&sources)).collect();
        let _ = std::fs::remove_dir_all(&dir);
        out
    }

    fn check_one(source: &str) -> Vec<String> {
        check_modules(&[("Main.alm", source)])
    }

    fn only(source: &str, wanted: &str) -> String {
        let d = check_one(source);
        assert_eq!(d.len(), 1, "expected one diagnostic, got {d:#?}");
        assert!(d[0].contains(wanted), "expected {wanted:?} in {:?}", d[0]);
        d[0].clone()
    }

    #[test]
    fn a_field_must_exist_on_the_record() {
        let d = only(
            "type Cell is record value: int; link: ref Cell; end;\n\
             proc start()\n  var c: ref Cell;\nbegin\n  c.nope := 1;\nend;\n",
            "has no field `nope`",
        );
        assert!(d.contains("its fields are value, link"), "list them: {d}");
    }

    #[test]
    fn a_ref_is_followed_to_select_a_field() {
        // `c.value` where `c: ref Cell` reads the record the reference points at.
        assert!(
            check_one(
                "type Cell is record value: int; link: ref Cell; end;\n\
                 proc start()\n  var c: ref Cell;\nbegin\n  \
                 c.value := 1;\n  c.link.value := 2;\nend;\n"
            )
            .is_empty()
        );
    }

    #[test]
    fn only_a_record_has_fields_and_only_an_array_is_indexed() {
        only(
            "proc start()\n  var n: int;\nbegin\n  n.field := 1;\nend;\n",
            "has no fields",
        );
        only(
            "proc start()\n  var n: int;\nbegin\n  n[0] := 1;\nend;\n",
            "cannot be indexed",
        );
    }

    #[test]
    fn indexing_gives_the_element_type() {
        assert!(
            check_one(
                "type Cell is record value: int; end;\n\
                 proc start()\n  var a: array [4] of Cell;\n  var r: ref array of Cell;\n\
                 begin\n  a[0].value := 1;\n  r[1].value := 2;\nend;\n"
            )
            .is_empty()
        );
        only(
            "type Cell is record value: int; end;\n\
             proc start()\n  var a: array [4] of Cell;\nbegin\n  a[0].nope := 1;\nend;\n",
            "has no field `nope`",
        );
    }

    #[test]
    fn a_private_field_is_reachable_only_in_its_own_module() {
        // [4.1]: "a private field can be read and assigned only in the module that
        // declares the record type, and a use anywhere else is a compile error."
        // Inside its own module it is fine.
        assert!(
            check_one(
                "type Account is record name: String; private balance: int; end;\n\
                 proc credit(a: ref Account, n: int)\nbegin\n  \
                 a.balance := a.balance + n;\nend;\n"
            )
            .is_empty()
        );
        // From another module it is not.
        let d = check_modules(&[
            (
                "Main.alm",
                "import Bank;\nproc start()\n  var a: ref Bank::Account;\n  var n: int;\n\
                 begin\n  n := a.balance;\nend;\n",
            ),
            (
                "Bank.alm",
                "type Account is record name: String; private balance: int; end;\n",
            ),
        ]);
        assert_eq!(d.len(), 1, "{d:#?}");
        assert!(
            d[0].contains("is a private field of a record declared in `Bank`"),
            "{d:?}"
        );
        assert!(
            d[0].contains("declared `private` here"),
            "point at it: {d:?}"
        );
    }

    #[test]
    fn a_visible_field_of_another_modules_record_is_fine() {
        // "Other modules can still hold, pass, copy and compare whole records with
        // private fields" [4.1] — and read the visible ones.
        assert!(
            check_modules(&[
                (
                    "Main.alm",
                    "import Bank;\nproc start()\n  var a: ref Bank::Account;\n  var s: String;\n\
                     begin\n  s := a.name;\nend;\n",
                ),
                (
                    "Bank.alm",
                    "type Account is record name: String; private balance: int; end;\n",
                ),
            ])
            .is_empty()
        );
    }

    #[test]
    fn a_private_type_may_appear_in_a_visible_signature() {
        // [4.1]: "A private type may appear in the signature of a visible procedure:
        // other modules can pass its values around but cannot name the type." The
        // permissive half is the part worth a test — nothing may reject it.
        assert!(
            check_modules(&[
                (
                    "Main.alm",
                    "import Dep;\nproc start()\n  var n: int;\nbegin\n                       n := Dep::idOf(Dep::make(7));\nend;\n",
                ),
                (
                    "Dep.alm",
                    "private type Handle is record id: int; end;\n\
                     proc make(n: int): ref Handle\n  var h: ref Handle;\nbegin\n                       h := new(Handle);\n  h.id := n;\n  return h;\nend;\n\
                     proc idOf(h: ref Handle): int\nbegin\n  return h.id;\nend;\n",
                ),
            ])
            .is_empty()
        );
    }

    #[test]
    fn equality_is_rejected_where_the_spec_forbids_it() {
        // [7.1]: not defined on references, mailboxes, replies, views, publishers,
        // tasks or files, nor on a record or array containing one.
        let d = only(
            "type Cell is record value: int; link: ref Cell; end;\n\
             proc start()\n  var a: Cell;\n  var b: Cell;\n  var same: bool;\nbegin\n  \
             same := a = b;\nend;\n",
            "`=` is not defined on",
        );
        assert!(
            d.contains("it contains ref") || d.contains("it contains"),
            "say which part stops it: {d}"
        );
        // A reference itself.
        let d = only(
            "type Cell is record value: int; end;\n\
             proc start()\n  var a: ref Cell;\n  var b: ref Cell;\n  var same: bool;\n\
             begin\n  same := a = b;\nend;\n",
            "`=` is not defined on",
        );
        assert!(d.contains("use `~`"), "suggest the right operator: {d}");
    }

    #[test]
    fn equality_is_allowed_on_reference_free_values() {
        assert!(
            check_one(
                "type Point is record x: int; y: int; end;\n\
                 proc start()\n  var a: Point;\n  var b: Point;\n  var same: bool;\n\
                 begin\n  same := a = b;\nend;\n"
            )
            .is_empty()
        );
    }

    #[test]
    fn equality_needs_two_values_of_one_type() {
        // Type identity is by name [3.5], so two different declared types do not
        // compare even when they are declared the same way.
        let d = only(
            "type A is record x: int; end;\n\
             type B is record x: int; end;\n\
             proc start()\n  var a: A;\n  var b: B;\n  var same: bool;\nbegin\n  \
             same := a = b;\nend;\n",
            "`=` compares two values of one type",
        );
        assert!(d.contains("Main::A") && d.contains("Main::B"), "{d}");
    }

    #[test]
    fn identity_is_rejected_where_the_spec_forbids_it() {
        // [7.1]: "`~` is defined only on references, mailboxes and views (and `nil`)."
        let d = only(
            "proc start()\n  var a: int;\n  var b: int;\n  var same: bool;\nbegin\n  \
             same := a ~ b;\nend;\n",
            "is not a reference, a mailbox or a view",
        );
        assert!(d.contains("use `=`"), "suggest the right operator: {d}");
    }

    #[test]
    fn identity_is_allowed_on_references_mailboxes_and_views() {
        assert!(
            check_one(
                "type R is record x: int; end;\n\
                 proc start()\n  var a: ref R;\n  var b: ref R;\n  var m: mailbox of R;\n\
                 var v: view of R;\n  var same: bool;\nbegin\n  \
                 same := a ~ b;\n  same := a ~ nil;\n  same := m ~ m;\n  same := v ~ v;\n\
                 end;\n"
            )
            .is_empty()
        );
    }

    #[test]
    fn a_tap_is_taken_by_assigning_an_owning_reference_to_it() {
        // There is no operator for making a tap: the declared types say which is meant
        // [7.6]. This is the repaired `find` of [11], in miniature.
        assert!(
            check_one(
                "type Node is record key: int; left: ref Node; right: ref Node; end;\n\
                 proc find(root: ref Node, k: int): tap Node\n  var cur: tap Node;\n\
                 begin\n  cur := root;\n  while not (cur ~ nil) do\n    \
                 if k < cur.key then\n      cur := cur.left;\n    else\n      \
                 cur := cur.right;\n    end;\n  end;\n  return nil;\nend;\n"
            )
            .is_empty()
        );
    }

    #[test]
    fn a_tap_cannot_become_an_owner() {
        let e = check_one(
            "type Node is record key: int; end;\n\
             proc start()\n  var owner: ref Node;\n  var t: tap Node;\nbegin\n  \
             owner := t;\nend;\n",
        );
        assert!(
            e.iter()
                .any(|m| m.contains("a `tap` does not own its object")),
            "{e:?}"
        );
    }

    #[test]
    fn a_tap_reaches_fields_elements_and_identity() {
        // A tap is as capable as a borrow; only ownership differs [7.6].
        assert!(
            check_one(
                "type Node is record key: int; end;\n\
                 proc start()\n  var t: tap Node;\n  var a: tap array of int;\n  \
                 var n: int;\n  var same: bool;\nbegin\n  n := t.key;\n  \
                 n := a[0];\n  same := t ~ nil;\nend;\n"
            )
            .is_empty()
        );
    }

    #[test]
    fn a_byte_is_a_number_that_mixes_with_int() {
        // [7.3]: `byte` mixes with `int` in arithmetic; the range check is on assignment.
        assert!(
            check_one(
                "proc start()\n  var b: byte;\n  var n: int;\n  \
                 var buf: ref array of byte;\nbegin\n  b := 255;\n  n := b + 1;\n  \
                 buf := new(array of byte, 16);\n  b := buf[0];\nend;\n"
            )
            .is_empty()
        );
    }

    #[test]
    fn the_scale_rules_of_section_seven_four() {
        // "Addition and subtraction are exact, with the larger of the two scales.
        // Multiplication is exact, and the scales add ... Division `/` gives the
        // quotient at the sum of the two scales."
        //
        // The scales are not observable until an assignment is range-checked, so what
        // is asserted here is that every legal combination is accepted and the illegal
        // one is not.
        assert!(
            check_one(
                "type Money is fixed(9, 2);\n\
                 proc start()\n  var a: Money;\n  var b: Money;\n  var n: int;\n                   var m: fixed(9, 4);\nbegin\n                   m := a + b;\n  m := a - b;\n  m := a * b;\n  m := a / b;\n                   m := a + n;\n  m := n * a;\n  m := a / n;\n  n := n + 1;\n                   n := n * 2;\n  n := n div 2;\n  n := n mod 2;\nend;\n"
            )
            .is_empty()
        );
    }

    #[test]
    fn slash_on_two_ints_is_rejected_in_an_expression() {
        // [7.4]: "`/` with two `int` operands is a compile error; use `div`." The
        // constant evaluator already refused this; now an ordinary expression does.
        let d = only(
            "proc start()\n  var n: int;\n  var m: fixed(9, 2);\nbegin\n               m := n / 2;\nend;\n",
            "use `div`",
        );
        assert!(d.contains("two `int` operands"), "{d}");
        // One `fixed` operand makes it legal, including an `int` literal divisor.
        assert!(
            check_one(
                "proc start()\n  var x: fixed(9, 2);\n  var m: fixed(9, 4);\nbegin\n                   m := x / 2;\n  m := 1v0 / 3v0;\nend;\n"
            )
            .is_empty()
        );
    }

    #[test]
    fn div_and_mod_take_two_ints() {
        // [7.3]. The message points at `/`, which is the decimal operator.
        let d = only(
            "proc start()\n  var x: fixed(9, 2);\n  var n: int;\nbegin\n               n := x div 2;\nend;\n",
            "takes two `int` values",
        );
        assert!(d.contains("use `/`"), "suggest the right operator: {d}");
        only(
            "proc start()\n  var x: fixed(9, 2);\n  var n: int;\nbegin\n               n := 7 mod x;\nend;\n",
            "takes two `int` values",
        );
    }

    #[test]
    fn arithmetic_needs_numbers() {
        only(
            "proc start()\n  var b: bool;\n  var n: int;\nbegin\n  n := b + 1;\nend;\n",
            "`+` works on numbers",
        );
        only(
            "type R is record x: int; end;\n\
             proc start()\n  var r: R;\n  var n: int;\nbegin\n  n := r * 2;\nend;\n",
            "`*` works on numbers",
        );
        // `_` too.
        only(
            "proc start()\n  var b: bool;\n  var n: int;\nbegin\n  n := _b;\nend;\n",
            "`_` negates a number",
        );
    }

    #[test]
    fn ordering_compares_numbers_or_two_chars() {
        assert!(
            check_one(
                "proc start()\n  var x: fixed(9, 2);\n  var n: int;\n  var c: char;\n                   var d: char;\n  var b: bool;\nbegin\n                   b := n < 1;\n  b := x <= 2v5;\n  b := x > n;\n  b := c < d;\nend;\n"
            )
            .is_empty()
        );
        only(
            "proc start()\n  var b: bool;\n  var c: bool;\nbegin\n  b := b < c;\nend;\n",
            "`<` works on numbers",
        );
    }

    #[test]
    fn two_numbers_compare_with_equals_whatever_their_scales() {
        // [7.4]: "Comparison is by numeric value, so `1v5 = 1v50`." So `=` on two
        // numbers is not subject to the same-type rule that applies to records.
        assert!(
            check_one(
                "type Money is fixed(9, 2);\n\
                 proc start()\n  var a: Money;\n  var x: fixed(9, 4);\n  var n: int;\n                   var b: bool;\nbegin\n                   b := a = x;\n  b := a = n;\n  b := n = 1;\n  b := 1v5 = 1v50;\nend;\n"
            )
            .is_empty()
        );
    }

    // ---- the tag rules of [7.4] ------------------------------------------------

    const TAGS: &str = "type Dollars is fixed(12,2);\n\
         type Euros is fixed(12,2);\n";

    fn with_tags(body: &str) -> Vec<String> {
        check_one(&format!(
            "{TAGS}proc start()\n  \
             var price: Dollars;\n  var tax: Dollars;\n  var total: Dollars;\n  \
             var fare: Euros;\n  var plain: fixed(12,2);\n  var n: int;\n  \
             var ok: bool;\nbegin\n{body}end;\n"
        ))
    }

    #[test]
    fn two_different_tags_do_not_mix_under_plus_or_minus() {
        let d = with_tags("  total := price + fare;\n");
        assert_eq!(d.len(), 1, "{d:#?}");
        assert!(
            d[0].contains("`+` accepts two values with the same tag")
                && d[0].contains("`Main::Dollars`")
                && d[0].contains("`Main::Euros`"),
            "name both tags: {}",
            d[0]
        );
    }

    #[test]
    fn a_tag_mixes_with_an_untagged_value_and_keeps_the_tag() {
        // "`+`, `-` and the comparisons accept two values with the same tag, or one
        // tagged and one untagged value ... The result of `+` or `-` has the tag."
        assert!(
            with_tags(
                "  total := price + plain;\n  \
                 total := price + 1v00;\n  \
                 total := price + n;\n  \
                 total := price - tax;\n  \
                 plain := price + tax;\n"
            )
            .is_empty(),
            "all of these are legal [7.4]"
        );
    }

    #[test]
    fn the_comparisons_take_the_tag_rule_too() {
        for body in [
            "  ok := price < fare;\n",
            "  ok := price >= fare;\n",
            "  ok := price = fare;\n",
        ] {
            let d = with_tags(body);
            assert_eq!(d.len(), 1, "{body}: {d:#?}");
            assert!(
                d[0].contains("the same tag") && d[0].contains("[7.4]"),
                "{body}: {}",
                d[0]
            );
        }
    }

    #[test]
    fn every_other_operation_gives_an_untagged_result() {
        // "Every other operation (`*`, `/`, `div`, `mod`, ...) accepts any tags and
        // gives an untagged result." So this compiles, and justification.md §3 records
        // it as the known weakness of tags rather than a bug here.
        assert!(
            with_tags("  fare := total * 1;\n  fare := price / tax;\n").is_empty(),
            "an untagged result goes anywhere [7.4]"
        );
    }

    #[test]
    fn negation_keeps_the_tag() {
        // Amendment A-006.
        assert!(with_tags("  total := _price;\n").is_empty());
        let d = with_tags("  fare := _price;\n");
        assert_eq!(d.len(), 1, "{d:#?}");
        assert!(
            d[0].contains("cannot be assigned to a variable"),
            "{}",
            d[0]
        );
    }

    #[test]
    fn a_tagged_value_does_not_go_into_a_differently_tagged_variable() {
        let d = with_tags("  total := fare;\n");
        assert_eq!(d.len(), 1, "{d:#?}");
        assert!(
            d[0].contains("tagged `Main::Euros`") && d[0].contains("tagged `Main::Dollars`"),
            "{}",
            d[0]
        );
    }

    #[test]
    fn an_untagged_value_goes_either_way() {
        // "An untagged value, or a value with the same tag, can be assigned to a
        // variable of the named type. A tagged value can be assigned to an untagged
        // variable." [7.4]
        assert!(with_tags("  total := plain;\n  plain := total;\n  total := 1v00;\n").is_empty());
    }

    #[test]
    fn a_constant_and_an_enumeration_name_are_numbers() {
        assert!(
            check_one(
                "const Rate is 0v19;\nenum Get, Put;\n\
                 proc start()\n  var x: fixed(9,4);\n  var k: int;\nbegin\n  \
                 x := 1v00 * Rate;\n  k := Put + 1;\nend;\n"
            )
            .is_empty()
        );
        // And a constant's scale is its own: 0v19 is scale 2, so this product is
        // scale 4 and does not fit a scale-2 variable without `rounded`... which is a
        // run-time check [7.4], not this one. What is checked is that it is a number.
        let d = only(
            "const Rate is 0v19;\n\
             proc start()\n  var ok: bool;\nbegin\n  ok := Rate;\nend;\n",
            "cannot be assigned to bool",
        );
        assert!(d.contains("[3.5]"), "{d}");
    }

    // ---- what may be assigned to what ------------------------------------------

    #[test]
    fn nil_goes_only_where_nil_is_the_zero_value() {
        let good = "type Node is record key: int; end;\n\
             proc start()\n  var r: ref Node;\n  var q: task;\nbegin\n  \
             r := nil;\n  q := nil;\nend;\n";
        assert!(check_one(good).is_empty(), "{:#?}", check_one(good));
        let d = only(
            "proc start()\n  var n: int;\nbegin\n  n := nil;\nend;\n",
            "`nil` can be assigned only where `nil` is the zero value",
        );
        assert!(d.contains("[3.3]"), "{d}");
    }

    #[test]
    fn equality_is_not_defined_on_nil() {
        let d = only(
            "type Node is record key: int; end;\n\
             proc start()\n  var r: ref Node;\n  var ok: bool;\nbegin\n  \
             ok := r = nil;\nend;\n",
            "`=` is not defined on `nil`",
        );
        assert!(d.contains("use `~`"), "point at the right glyph: {d}");
    }

    #[test]
    fn two_declared_types_with_one_underlying_type_do_not_mix() {
        // Amendment A-005: the underlying types match, so this is not a structural
        // mismatch, but compatibility is by name [3.5].
        let d = only(
            "type Node is record key: int; end;\n\
             type P is ref Node;\n\
             type Q is ref Node;\n\
             proc start()\n  var p: P;\n  var q: Q;\nbegin\n  p := q;\nend;\n",
            "different declared types",
        );
        assert!(d.contains("compatibility is by name"), "{d}");
    }

    #[test]
    fn an_unnamed_value_goes_into_a_variable_of_a_named_type() {
        // The other half of A-005, and what the `concat` example of [11] relies on:
        // `r := new(array of char, n);` assigns an unnamed `ref array of char` to a
        // variable of the named type `String`.
        assert!(
            check_one(
                "type Node is record key: int; end;\n\
                 type P is ref Node;\n\
                 proc start()\n  var p: P;\n  var r: ref Node;\nbegin\n  \
                 p := r;\n  r := p;\nend;\n"
            )
            .is_empty()
        );
    }

    #[test]
    fn an_unrelated_type_is_not_assignable() {
        let d = only(
            "type Node is record key: int; end;\n\
             type Leaf is record key: int; end;\n\
             proc start()\n  var a: ref Node;\n  var b: ref Leaf;\nbegin\n  \
             a := b;\nend;\n",
            "assignment needs two values of one type",
        );
        assert!(d.contains("[3.5]"), "{d}");
    }

    #[test]
    fn a_record_variable_does_not_take_a_number() {
        only(
            "type Node is record key: int; end;\n\
             proc start()\n  var n: Node;\nbegin\n  n := 1;\nend;\n",
            "an `int` cannot be assigned to Main::Node",
        );
    }

    // ---- only a variable is assigned to ----------------------------------------

    #[test]
    fn a_constant_an_enumeration_name_and_a_procedure_are_not_variables() {
        for (source, wanted) in [
            (
                "const Size is 100;\nproc start()\nbegin\n  Size := 1;\nend;\n",
                "`Size` is a constant, so it cannot be assigned to [4]",
            ),
            (
                "enum Get, Put;\nproc start()\nbegin\n  Get := 1;\nend;\n",
                "an enumeration name",
            ),
            (
                "proc helper()\nbegin\nend;\nproc start()\nbegin\n  helper := 1;\nend;\n",
                "`helper` is a procedure",
            ),
        ] {
            let d = only(source, wanted);
            assert!(d.contains("declared here"), "point at it: {d}");
        }
    }

    #[test]
    fn a_shared_value_is_not_a_variable() {
        let d = only(
            "private proc make(): ref array of int\nbegin\n  \
             return new(array of int, 4);\nend;\n\
             share Table: ref array of int is make();\n\
             proc start()\nbegin\n  Table := nil;\nend;\n",
            "read-only data and not a variable",
        );
        assert!(d.contains("[4.2]"), "{d}");
    }

    #[test]
    fn rounded_rounds_a_number() {
        let d = only(
            "proc start()\n  var ok: bool;\nbegin\n  ok := rounded true;\nend;\n",
            "`rounded` rounds a number as it is assigned",
        );
        assert!(d.contains("[7.4]"), "{d}");
        // And on a number it says nothing, whatever the scales: losing digits is
        // `LostPrecision` at run time [7.4].
        assert!(
            check_one(
                "proc start()\n  var x: fixed(9,2);\nbegin\n  \
                 x := rounded 1v00 / 3v00;\nend;\n"
            )
            .is_empty()
        );
    }

    // ---- the numeric built-ins [7.4], [9.2], [9.5] -----------------------------

    fn with_numbers(body: &str) -> Vec<String> {
        check_one(&format!(
            "proc start()\n  \
             var a: fixed(9,2);\n  var b: fixed(9,2);\n  var w: fixed(9,4);\n  \
             var n: int;\n  var ok: bool;\n  var s: String;\nbegin\n{body}end;\n"
        ))
    }

    #[test]
    fn divide_and_rescale_give_the_scale_they_are_asked_for() {
        // [11]: "`a` is `0v125`, `b` is `2v68`, `c` is `0v3333`" — the scales are 3, 2
        // and 4, from the `k` argument and not from the operands.
        assert!(
            check_one(
                "proc start()\n  var a: fixed(7,3);\n  var b: fixed(7,2);\n  \
                 var c: fixed(7,4);\nbegin\n  \
                 a := divide(1v0, 8v0, 3);\n  \
                 b := rescale(2v675, 2, RoundHalfEven);\n  \
                 c := divide(1v00, 3v00, 4, RoundHalfAway);\nend;\n"
            )
            .is_empty()
        );
        // The scale is the `k`, so a narrower destination is a mismatch of scales,
        // which is `LostPrecision` at run time [7.4] — not an error here. What is an
        // error is asking for a scale that is not a constant `int` of 0 or more.
        let d = with_numbers("  w := divide(a, b, _1);\n");
        assert_eq!(d.len(), 1, "{d:#?}");
        assert!(d[0].contains("is 0 or more, and this is -1"), "{}", d[0]);
    }

    #[test]
    fn a_scale_argument_is_a_constant_expression() {
        let d = with_numbers("  w := rescale(a, n);\n");
        assert_eq!(d.len(), 1, "{d:#?}");
        assert!(
            d[0].contains("is not a constant") || d[0].contains("constant"),
            "say that it must be constant: {}",
            d[0]
        );
        // A named constant is one [4].
        assert!(
            check_one(
                "const Places is 4;\nproc start()\n  var a: fixed(9,2);\n  \
                 var w: fixed(9,4);\nbegin\n  w := rescale(a, Places);\nend;\n"
            )
            .is_empty()
        );
    }

    #[test]
    fn a_rounding_mode_is_one_of_the_six() {
        let d = with_numbers("  w := rescale(a, 4, n);\n");
        assert_eq!(d.len(), 1, "{d:#?}");
        assert!(
            d[0].contains("constant naming a rounding mode")
                && d[0].contains("RoundHalfAway, RoundHalfEven"),
            "list them: {}",
            d[0]
        );
        for mode in [
            "RoundHalfAway",
            "RoundHalfEven",
            "RoundDown",
            "RoundUp",
            "RoundFloor",
            "RoundCeiling",
        ] {
            assert!(
                with_numbers(&format!("  w := rescale(a, 4, {mode});\n")).is_empty(),
                "{mode} is a mode [7.4]"
            );
        }
    }

    #[test]
    fn the_whole_part_and_unit_built_ins_give_an_int() {
        assert!(
            with_numbers(
                "  n := floor(a);\n  n := ceiling(a);\n  n := truncate(a);\n  \
                 n := sign(a);\n  n := units(a);\n  n := scaleOf(a);\n  \
                 w := fromUnits(1250, 4);\n  w := abs(a);\n  w := min(a, w);\n  \
                 n := max(n, 1);\n"
            )
            .is_empty()
        );
        let d = with_numbers("  ok := floor(a);\n");
        assert_eq!(d.len(), 1, "{d:#?}");
        assert!(d[0].contains("cannot be assigned to bool"), "{}", d[0]);
    }

    #[test]
    fn power_of_a_fixed_base_multiplies_the_scale() {
        // [9.5]: "its scale is the scale of `b` times `e` ... `power(1v10, 2)` is
        // `1v2100`" — scale 2 times 2.
        assert!(
            check_one(
                "proc start()\n  var x: fixed(9,4);\n  var n: int;\nbegin\n  \
                 x := power(1v10, 2);\n  n := power(2, 10);\n  \
                 n := power(1v10, 0);\nend;\n"
            )
            .is_empty(),
            "`power(b, 0)` is the `int` 1 [9.5]"
        );
        // "For a `fixed` base, `e` must be a constant expression."
        let d = with_numbers("  w := power(a, n);\n");
        assert_eq!(d.len(), 1, "{d:#?}");
        assert!(d[0].contains("constant"), "{}", d[0]);
    }

    #[test]
    fn a_built_in_reports_its_argument_count_and_its_operands() {
        let d = with_numbers("  w := divide(a, b);\n");
        assert_eq!(d.len(), 1, "{d:#?}");
        assert!(
            d[0].contains(
                "`divide` takes `divide(a, b, k)`, or four arguments with a \
                           rounding mode, and this call has 2 arguments"
            ),
            "{}",
            d[0]
        );
        let d = with_numbers("  w := divide(ok, b, 2);\n");
        assert_eq!(d.len(), 1, "{d:#?}");
        assert!(d[0].contains("`divide` works on numbers"), "{}", d[0]);
    }

    #[test]
    fn a_module_may_hide_a_built_in() {
        // [4.1]: a top-level declaration hides a library name, and `divide` is not on
        // the unhidable list. So this `divide` is the module's own, with its own
        // signature, and the built-in rules do not apply to it.
        assert!(
            check_one(
                "proc divide(a: int, b: int): int\nbegin\n  return a div b;\nend;\n\
                 proc start()\n  var n: int;\nbegin\n  n := divide(7, 2);\nend;\n"
            )
            .is_empty()
        );
    }

    // ---- single rounding [7.4] -------------------------------------------------

    #[test]
    fn a_rounded_assignment_that_rounds_once_says_nothing() {
        for body in [
            "  a := rounded b / 2v00;\n",
            "  a := rounded (b / 2v00);\n",
            "  a := rounded divide(b, 2v00, 4);\n",
            "  a := rounded strFixed(s, 4);\n",
            "  a := rounded b * 3v00;\n",
            "  a := rounded rescale(b, 4, RoundHalfEven);\n",
        ] {
            assert!(
                with_numbers(body).is_empty(),
                "{body} rounds once [7.4]: {:#?}",
                with_numbers(body)
            );
        }
    }

    #[test]
    fn a_rounded_assignment_that_rounds_twice_says_so() {
        let d = with_numbers("  a := rounded b / 2v00 + 1v00;\n");
        assert_eq!(d.len(), 1, "{d:#?}");
        assert!(
            d[0].contains("warning") && d[0].contains("rounds 2 times"),
            "{}",
            d[0]
        );
        assert!(
            d[0].contains("a division rounds here"),
            "point at it: {}",
            d[0]
        );
        let d = with_numbers("  a := rounded (b / 2v00) / 3v00;\n");
        assert!(d[0].contains("rounds 3 times"), "{}", d[0]);
        // Without `rounded` there is nothing to say: losing a digit raises
        // `LostPrecision` at run time, which is loud enough [7.4].
        assert!(with_numbers("  a := b / 2v00 + 1v00;\n").is_empty());
    }

    #[test]
    fn a_condition_must_be_a_bool() {
        only(
            "proc start()\n  var n: int;\nbegin\n  if n then\n    n := 1;\n  end;\nend;\n",
            "the condition of an `if` or `elsif` must be a `bool`",
        );
        only(
            "proc start()\n  var n: int;\nbegin\n  while n do\n    n := 1;\n  end;\nend;\n",
            "the condition of a `while` must be a `bool`",
        );
        only(
            "proc start()\n  var n: int;\n  var b: bool;\nbegin\n  b := not n;\nend;\n",
            "the condition of `not` must be a `bool`",
        );
        only(
            "proc start()\n  var n: int;\n  var b: bool;\nbegin\n  b := b and n;\nend;\n",
            "the condition of `and` must be a `bool`",
        );
    }

    #[test]
    fn a_bool_condition_is_accepted_in_every_form() {
        assert!(
            check_one(
                "proc start()\n  var b: bool;\n  var c: bool;\nbegin\n  \
                 if b and c then\n    b := not c;\n  elsif b or c then\n    b := false;\n  \
                 end;\n  while b do\n    b := false;\n  end;\nend;\n"
            )
            .is_empty()
        );
    }
}
