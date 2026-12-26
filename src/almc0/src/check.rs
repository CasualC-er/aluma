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

use std::collections::{BTreeMap, BTreeSet};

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

/// What checking learned that lowering needs, so that lowering does not type the
/// program a second time.
///
/// Keyed by span, which is unique per expression: two expressions cannot occupy the
/// same source range, since one of them would contain the other.
///
/// The value is a [`Typed`] and not a `TypeId` because a `TypeId` is not enough. An
/// untyped numeric result carries a scale and no precision [7.4], which lowering needs
/// in order to charge a `fixed` operation; and `nil` "has no type of its own" [3.3], so
/// its type comes from the place it is assigned to.
#[derive(Debug)]
pub struct Facts {
    pub expr_types: BTreeMap<Span, Typed>,
    /// The signature table, built here and needed again by lowering, which must know a
    /// call's result type and which of its parameters are `ref`.
    pub sigs: crate::sig::Signatures,
    /// Every constant-expression argument the checker folded, by the argument's span:
    /// the `k` of `divide`, `rescale`, `strFixed` and `fromUnits`, and the exponent of
    /// `power` on a `fixed` base [7.4, 9.5].
    ///
    /// Lowering needs each of them — the scale of a `divide` is not in its operands —
    /// and must not fold them again. Folding one can need the scale of a *variable*,
    /// which only the type graph has, and `scaleOf` folds in every expression position;
    /// a second copy of that walk would be a second chance to disagree about which
    /// programs fold at all.
    pub folded: BTreeMap<Span, i64>,
    /// The right-hand sides that **are** a single rounding step [7.4], by span.
    ///
    /// Recorded here rather than recomputed in lowering, because deciding it needs to
    /// know whether `divide` means the library's or the module's own [4.1] — a scope
    /// question the checker has already answered and lowering cannot. Two copies of that
    /// rule would be two chances to disagree about which assignment rounds twice.
    pub single_rounding: BTreeSet<Span>,
}

impl Facts {
    /// The recorded type of an expression.
    pub fn of(&self, e: &Expr) -> Typed {
        self.expr_types
            .get(&e.span)
            .copied()
            .unwrap_or(Typed::Unknown)
    }
}

/// Check every module. Reports into `diags`, and returns what lowering needs.
pub fn check(
    loaded: &Loaded,
    symbols: &Symbols,
    types: &Types,
    consts: &crate::consts::Consts,
    options: &alm_core::options::Options,
    diags: &mut Diagnostics,
) -> Facts {
    // The signature table first: a call may precede the declaration it names, both
    // across modules and inside an `also` group [4.3, 7.2].
    let sigs = crate::sig::collect(loaded, types, consts);
    // Then the declaration-level rules, which do not depend on any body.
    declarations(loaded, types, consts, diags);
    // Generic instances: argument fitting, interning and the nesting limit [4.4]. The
    // instance table is what Phase 3 lowers one copy of each instance from.
    let _instances = crate::generic::check(loaded, types, consts, &sigs, diags);
    let mut expr_types: BTreeMap<Span, Typed> = BTreeMap::new();
    let mut single_rounding: BTreeSet<Span> = BTreeSet::new();
    let mut folded: BTreeMap<Span, i64> = BTreeMap::new();
    for m in &loaded.modules {
        let Some(program) = &m.program else { continue };
        for decl in &program.decls {
            // A `share`'s initializer is an expression, and nothing had been checking
            // it: [4.2] runs it "in a pseudo-task of its own" and copies "its result"
            // into the shared region, so it is an expression whose type must reach the
            // declared type. Checked as the `return` it is, which is also the shape
            // lowering gives it, so one rule covers both.
            if let DeclKind::Share { ty, value, .. } = &decl.kind {
                let mut builder = crate::types::Lookup {
                    module: &m.name,
                    types,
                    consts,
                };
                let result = builder.resolve(ty);
                let mut c = Checker {
                    module: &m.name,
                    symbols,
                    types,
                    consts,
                    options,
                    locals: BTreeMap::new(),
                    borrows: BTreeSet::new(),
                    expr_types: &mut expr_types,
                    single_rounding: &mut single_rounding,
                    folded: &mut folded,
                    sigs: &sigs,
                    proc_params: BTreeMap::new(),
                    result,
                    has_result: true,
                    loops: 0,
                    diags,
                };
                c.stmt(&Stmt {
                    kind: StmtKind::Return(Some(value.clone())),
                    span: value.span,
                });
                continue;
            }
            if let DeclKind::Proc {
                name, params, body, ..
            } = &decl.kind
            {
                let mut locals: BTreeMap<String, TypeId> = BTreeMap::new();
                let mut borrows: BTreeSet<String> = BTreeSet::new();
                let mut proc_params: BTreeMap<String, crate::sig::Param> = BTreeMap::new();
                let mut builder = crate::types::Lookup {
                    module: &m.name,
                    types,
                    consts,
                };
                for p in params {
                    match &p.ty {
                        ParamType::Value(t) => {
                            if let Some(id) = builder.resolve(t) {
                                // A `ref` parameter is a **borrow** [7.2]. Recorded by
                                // name, because the clauses below are about the
                                // parameter itself and not about anything reached
                                // through it: `p.next` is an owning field.
                                if builder.types.is_ref(id) {
                                    borrows.insert(p.name.text.clone());
                                }
                                locals.insert(p.name.text.clone(), id);
                            }
                        }
                        ParamType::Proc {
                            params: inner,
                            result,
                            ..
                        } => {
                            proc_params.insert(
                                p.name.text.clone(),
                                crate::sig::Param::Proc {
                                    params: inner.iter().map(|t| builder.resolve(t)).collect(),
                                    result: result.as_ref().and_then(|t| builder.resolve(t)),
                                    has_result: result.is_some(),
                                },
                            );
                        }
                    }
                }
                for v in &body.vars {
                    if let Some(id) = builder.resolve(&v.ty) {
                        locals.insert(v.name.text.clone(), id);
                    }
                }
                let sig = sigs.get(&m.name, &name.text);
                let mut c = Checker {
                    module: &m.name,
                    symbols,
                    types,
                    consts,
                    options,
                    locals,
                    borrows,
                    expr_types: &mut expr_types,
                    single_rounding: &mut single_rounding,
                    folded: &mut folded,
                    sigs: &sigs,
                    proc_params,
                    result: sig.and_then(|s| s.result),
                    has_result: sig.is_some_and(|s| s.has_result),
                    loops: 0,
                    diags,
                };
                for s in &body.body {
                    c.stmt(s);
                }
            }
        }
    }
    Facts {
        expr_types,
        sigs,
        single_rounding,
        folded,
    }
}

/// The rules that depend only on declarations, not on any procedure body.
///
/// Each is checked where the type is *written*, so the error names the `inbox of R`, the
/// `publisher of V` or the `share` line that has to change, rather than the record that
/// happens to contain the offending field.
/// Does this library name give a result?
///
/// `Some` only for the built-ins whose result `Checker::call` computes — the two must
/// agree, because `void_rule` reads this one and the type of the expression comes from
/// that one. `None` means "not decided here yet", which is honest for the task, handle
/// and view calls (Phase 6) and for the library procedures whose signatures are ordinary
/// Alúma code in `lib/std` (Phase 4). While this returned `None` for *every* library
/// name, `divide(a, b, 2);` as a statement compiled in silence, against [7.2].
fn builtin_has_result(name: &str) -> Option<bool> {
    // Every arm of `Checker::call` that yields a type other than `Typed::Unknown`.
    const WITH_RESULT: [&str; 23] = [
        "divide",
        "rescale",
        "strFixed",
        "fromUnits",
        "units",
        "floor",
        "ceiling",
        "truncate",
        "sign",
        "scaleOf",
        "abs",
        "min",
        "max",
        "power",
        "spawn",
        "self",
        "link",
        "replyTo",
        "ended",
        "closing",
        "failed",
        "len",
        "fixedStr",
    ];
    WITH_RESULT.contains(&name).then_some(true)
}

fn declarations(
    loaded: &Loaded,
    types: &Types,
    consts: &crate::consts::Consts,
    diags: &mut Diagnostics,
) {
    for m in &loaded.modules {
        let Some(program) = &m.program else { continue };
        let mut lookup = crate::types::Lookup {
            module: &m.name,
            types,
            consts,
        };
        let mut starts: Vec<Span> = Vec::new();
        for decl in &program.decls {
            match &decl.kind {
                DeclKind::Type { ty, .. } => type_rules(ty, &mut lookup, types, diags),
                DeclKind::Share { name, ty, .. } => {
                    type_rules(ty, &mut lookup, types, diags);
                    // "`T` must be a type that a message may carry and that may be
                    // published" [4.2].
                    if let Some(id) = lookup.resolve(ty)
                        && let Some(bad) =
                            crate::restrict::offender(types, id, crate::restrict::Use::Shared)
                    {
                        diags.push(
                            Diagnostic::error(
                                ty.span,
                                crate::restrict::why(crate::restrict::Use::Shared, &bad),
                            )
                            .note(
                                name.span,
                                "a shared value is built before round 1 and read by \
                                 every task [4.2]"
                                    .to_owned(),
                            ),
                        );
                    }
                }
                DeclKind::Proc {
                    name,
                    params,
                    result,
                    body,
                } => {
                    for p in params {
                        match &p.ty {
                            ParamType::Value(t) => type_rules(t, &mut lookup, types, diags),
                            ParamType::Proc {
                                params: inner,
                                result,
                                ..
                            } => {
                                for t in inner {
                                    type_rules(t, &mut lookup, types, diags);
                                }
                                if let Some(t) = result {
                                    type_rules(t, &mut lookup, types, diags);
                                }
                            }
                        }
                    }
                    if let Some(t) = result {
                        type_rules(t, &mut lookup, types, diags);
                    }
                    for v in &body.vars {
                        type_rules(&v.ty, &mut lookup, types, diags);
                    }
                    if name.text == "start" {
                        starts.push(name.span);
                        start_form(name, params, result, &m.name, loaded, diags);
                    }
                }
                _ => {}
            }
        }
        let _ = starts;
    }
}

/// "A program declares a procedure named `start`, in one of four forms: `start()`,
/// `start(): int`, `start(queue: inbox of R)` or `start(queue: inbox of R): int`" [9.1].
///
/// That only the main module may declare it is checked by the loader [4.1]; what is
/// checked here is the shape.
fn start_form(
    name: &crate::ast::Ident,
    params: &[crate::ast::Param],
    result: &Option<Type>,
    module: &str,
    loaded: &Loaded,
    diags: &mut Diagnostics,
) {
    // Only the main module's `start` is the entry point; another module declaring one is
    // the loader's error, not a wrong entry point.
    if loaded
        .modules
        .get(loaded.main)
        .is_none_or(|m| m.name != module)
    {
        return;
    }
    let forms = "`start()`, `start(): int`, `start(queue: inbox of R)` or \
                 `start(queue: inbox of R): int`";
    if params.len() > 1 {
        diags.error(
            name.span,
            format!("`start` takes no parameter or one `inbox`: the four forms are {forms} [9.1]"),
        );
    } else if let Some(p) = params.first() {
        let ok = matches!(&p.ty, ParamType::Value(t) if matches!(t.kind, crate::ast::TypeKind::Inbox(_)));
        if !ok {
            diags.error(
                p.span,
                format!("`start`'s only parameter may be an `inbox of R`: the four forms are {forms} [9.1]"),
            );
        }
    }
    if let Some(t) = result
        && !matches!(t.kind, crate::ast::TypeKind::Int)
    {
        diags.error(
            t.span,
            format!(
                "`start` gives an `int` exit status or no result at all: the four forms \
                 are {forms} [9.1]"
            ),
        );
    }
}

/// `inbox of R`, `mailbox of R` and `reply of R` carry messages [8.2]; `publisher of V`
/// and `view of V` carry published graphs [8.12]. Recurse so that a record field or an
/// array element is checked too.
fn type_rules(
    ty: &Type,
    lookup: &mut crate::types::Lookup,
    types: &Types,
    diags: &mut Diagnostics,
) {
    use crate::ast::TypeKind as T;
    use crate::restrict::Use;
    let carried = match &ty.kind {
        T::Inbox(q) | T::Mailbox(q) | T::Reply(q) => Some((q, Use::Message)),
        T::View(q) | T::Publisher(q) => Some((q, Use::Published)),
        T::Task(Some(q)) => Some((q, Use::Message)),
        _ => None,
    };
    if let Some((q, what)) = carried
        && let Some(id) = lookup.named(q)
    {
        if let Some(bad) = crate::restrict::offender(types, id, what) {
            diags.error(ty.span, crate::restrict::why(what, &bad));
        }
        // "`R` is a record type" [8.2, 8.12].
        if !matches!(
            types.kind(types.underlying(id)),
            crate::types::TypeKind::Record { .. } | crate::types::TypeKind::Error
        ) {
            diags.error(
                ty.span,
                format!(
                    "the message or published type must be a record type, and {} is not \
                     [8.2, 8.12]",
                    types.describe(id)
                ),
            );
        }
    }
    // What a `ref` or a `tap` may name. [3.2]: "References never point to `int`,
    // `bool`, `char`, `byte` or `fixed` values", and `ir.md` §8.1 adds the other half,
    // that a reference never names another reference — the half the acyclicity argument
    // rests on, since a `ref` costs one unit and never reaches its referent's layout.
    //
    // Unenforced until now, because the grammar wants a *name* after `ref` and so hides
    // it: `ref int` is a syntax error, while `type N is int; var p: ref N;` compiled, and
    // so did `type Buf is ref array of int; var q: tap Buf;`. Nothing could ever make
    // either non-`nil` — `new` takes a record or an `array of T` — so the types were
    // inhabited by `nil` alone.
    if let T::Ref(q) | T::Tap(q) = &ty.kind
        && let Some(id) = lookup.named(q)
    {
        use crate::types::TypeKind as K;
        let ok = matches!(
            types.kind(types.underlying(id)),
            // A type parameter is opaque inside a generic module [4.4], and is checked
            // at the instance; `Error` has been reported already.
            K::Record { .. } | K::Array { .. } | K::Parameter { .. } | K::Error
        );
        if !ok {
            diags.error(
                ty.span,
                format!(
                    "a `ref` or a `tap` names a record or a fixed-length array, and {} is {} [3.2]",
                    types.describe(id),
                    types.describe(types.underlying(id))
                ),
            );
        }
    }
    match &ty.kind {
        T::Array { element, .. } | T::RefArray(element) | T::TapArray(element) => {
            type_rules(element, lookup, types, diags);
        }
        T::Record { fields } => {
            for f in fields {
                type_rules(&f.ty, lookup, types, diags);
            }
        }
        _ => {}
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
    /// The names of the `ref` parameters, which borrow [7.2].
    borrows: BTreeSet<String>,
    /// Filled in as expressions are typed, for lowering.
    expr_types: &'d mut BTreeMap<Span, Typed>,
    /// Right-hand sides that are a single rounding step, for lowering (7.4).
    single_rounding: &'d mut BTreeSet<Span>,
    /// See [`Facts::folded`].
    folded: &'d mut BTreeMap<Span, i64>,
    /// Every user procedure in the program [7.2].
    sigs: &'a crate::sig::Signatures,
    /// The procedure parameters of the procedure being checked. They are second-class
    /// [7.2], so they live here and not in `locals`: they have no type a variable could
    /// have.
    proc_params: BTreeMap<String, crate::sig::Param>,
    /// The result of the procedure being checked, for `return` [7.2].
    result: Option<TypeId>,
    has_result: bool,
    /// How many `while` loops enclose the statement being checked, for `exit`, `next`
    /// and `defer` [5].
    loops: usize,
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
                if self.require_variable(target) {
                    self.assign(into, from, *rounded, target.span, value.span);
                }
                self.borrow_does_not_escape(value, into.id(), "assigned to", target.span);
                if *rounded {
                    self.one_rounding(value);
                }
            }
            StmtKind::Call { call, void } => {
                self.call(call);
                self.void_rule(call, *void);
            }
            StmtKind::Defer { call, void } => {
                // "A deferred call is an ordinary call" [5.1]: the same rules apply.
                self.call(call);
                self.void_rule(call, *void);
                // "`defer` may not appear inside a `while`" [5.1]: the number of
                // deferred calls a frame can hold has to be bounded by the program text.
                if self.loops > 0 {
                    self.diags.error(
                        stmt.span,
                        "`defer` cannot appear inside a `while`: the calls a frame may \
                         hold are bounded by the program text, and a loop would make \
                         the number depend on the run [5.1]"
                            .to_owned(),
                    );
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
                self.loops += 1;
                for s in body {
                    self.stmt(s);
                }
                self.loops -= 1;
            }
            StmtKind::Return(Some(e)) => {
                let got = self.expr(e);
                self.borrow_does_not_escape(e, self.result, "returned as", stmt.span);
                if self.has_result {
                    self.assign(
                        self.result.map_or(Typed::Unknown, Typed::Known),
                        got,
                        false,
                        stmt.span,
                        e.span,
                    );
                } else {
                    self.diags.error(
                        e.span,
                        "this procedure has no result, so `return` takes no value [7.2]".to_owned(),
                    );
                }
            }
            StmtKind::Return(None) => {
                if self.has_result {
                    self.diags.error(
                        stmt.span,
                        format!(
                            "this procedure gives {}, so `return` needs a value [7.2]",
                            self.result
                                .map_or("a result".to_owned(), |r| self.types.describe(r))
                        ),
                    );
                }
            }
            StmtKind::Exit | StmtKind::Next => {
                // "`exit` leaves the innermost `while`, `next` begins its next round"
                // [5]: outside a loop there is nothing for either to name.
                if self.loops == 0 {
                    let word = if matches!(stmt.kind, StmtKind::Exit) {
                        "exit"
                    } else {
                        "next"
                    };
                    self.diags.error(
                        stmt.span,
                        format!("`{word}` is only allowed inside a `while` [5]"),
                    );
                }
            }
            StmtKind::Raise(_) => {}
            StmtKind::Try { body, handlers } => {
                for s in body {
                    self.stmt(s);
                }
                for (i, h) in handlers.iter().enumerate() {
                    // "A handler that names no exception catches every exception and
                    // must be the last" [5]: one that is not last makes every handler
                    // after it unreachable.
                    if h.exceptions.is_empty() && i + 1 < handlers.len() {
                        self.diags.push(
                            Diagnostic::error(
                                h.span,
                                "a `catch` that names no exception catches every \
                                 exception, so it must be the last handler [5]"
                                    .to_owned(),
                            )
                            .note(
                                handlers[i + 1].span,
                                "this handler can never be reached".to_owned(),
                            ),
                        );
                    }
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

    /// Type an expression, recording the answer for lowering.
    fn expr(&mut self, e: &Expr) -> Typed {
        let t = self.expr_inner(e);
        self.expr_types.insert(e.span, t);
        t
    }

    fn expr_inner(&mut self, e: &Expr) -> Typed {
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
                if self.callee_has_result(call) == Some(false) {
                    self.diags.error(
                        call.span,
                        format!(
                            "`{}` has no result, so this call is a statement and not an \
                             expression [7.2]",
                            self.callee_name(&call.callee)
                        ),
                    );
                }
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
            // "`new(R)` creates a zeroed record, and `new(array of T, n)` creates a
            // zeroed array of length `n` ... `new` yields an owning reference" [7.6].
            //
            // This arm said `Unknown` until lowering asked it for a type. The cost was
            // not only a missing type: `n := new(Cell)` with `n` an `int` compiled in
            // silence, and so did a `new(array of int, true)`.
            ExprKind::New(ty) => self.new_record(ty),
            ExprKind::NewArray { element, length } => self.new_array(element, length),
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
    /// `new(R)`: `R` must be a record type, and the result is `ref R` [7.6].
    fn new_record(&mut self, ty: &crate::ast::Type) -> Typed {
        let Some(id) = self.resolve_written(ty) else {
            return Typed::Unknown;
        };
        if !matches!(
            self.types.kind(self.types.underlying(id)),
            crate::types::TypeKind::Record { .. }
        ) {
            self.diags.error(
                ty.span,
                format!(
                    "`new(R)` creates a record, and {} is not a record type [7.6]",
                    self.types.describe(id)
                ),
            );
            return Typed::Unknown;
        }
        self.reference_to(id, ty.span, false)
    }

    /// `new(array of T, n)`: the result is `ref array of T`, and `n` is an `int` whose
    /// negative values raise `NegativeSize` at run time [7.6].
    fn new_array(&mut self, element: &crate::ast::Type, length: &Expr) -> Typed {
        let got = self.expr(length);
        if self.numeric(got).map(|n| n.num) != Some(Num::Int) && got != Typed::Unknown {
            self.diags.error(
                length.span,
                format!(
                    "the length of a new array is an `int`, and this is {} [7.6]",
                    self.describe(got)
                ),
            );
        }
        let Some(id) = self.resolve_written(element) else {
            return Typed::Unknown;
        };
        self.reference_to(id, element.span, true)
    }

    /// `ref R`, or `ref array of T`, as the graph already holds it.
    ///
    /// The graph is built once, so this must *find* the id rather than make one, or two
    /// spellings of one type would compare unequal and name equivalence would break
    /// [3.5]. The type builder interns both forms for every `new` it walks.
    fn reference_to(&mut self, inner: TypeId, at: Span, array: bool) -> Typed {
        match self.types.reference_to(inner, array) {
            Some(id) => Typed::Known(id),
            None => {
                // Only reachable if the builder and this disagree about what a `new`
                // denotes, which is a compiler bug rather than a program error.
                self.diags.error(
                    at,
                    "almc0: the type graph does not hold the reference type this `new` \
                     yields; this is a bug in the compiler"
                        .to_owned(),
                );
                Typed::Unknown
            }
        }
    }

    fn resolve_written(&self, ty: &crate::ast::Type) -> Option<TypeId> {
        crate::types::Lookup {
            module: self.module,
            types: self.types,
            consts: self.consts,
        }
        .resolve(ty)
    }

    fn designator(&mut self, d: &Designator) -> Typed {
        let t = self.designator_inner(d);
        self.expr_types.insert(d.span, t);
        t
    }

    fn designator_inner(&mut self, d: &Designator) -> Typed {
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
        let written = q
            .module
            .as_ref()
            .map(|m| m.text.as_str())
            .unwrap_or(self.module);
        let home = self.symbol_home(written);
        let module = home.as_str();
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
                // "`share ident : type is expr ;`" [4.2] has a declared type, now in the
                // signature table. What cannot be *done* with it — assignment — is
                // `is_variable`'s business, not this one's.
                SymbolKind::Share => {
                    // The *instance's* share, not the generic module's: "shared values
                    // ... exist once per instance" [4.4], and only the instance's entry
                    // has the arguments put in.
                    return match self.sigs.share(&self.sig_home(Some(written)), &q.name.text) {
                        Some(Some(id)) => Typed::Known(id),
                        // Declared, but its type did not resolve: already reported.
                        Some(None) | None => Typed::Unknown,
                    };
                }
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
        if rounding::single(value, &|c| self.rounding_step(c)).is_some() {
            // Lowering needs this: the step rounds to the destination's scale and the
            // assignment then emits no rescale of its own.
            self.single_rounding.insert(value.span);
            return;
        }
        if steps.is_empty() {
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

    /// A `std` procedure with a signature: checked and typed from the table.
    ///
    /// `std` as the module, not the current one, which is what separates this from
    /// `user_call`: the name reached here through `library_call`, so it is the library's
    /// and not the program's, and [4.1]'s hiding rules were applied there.
    fn library_sig_call(&mut self, call: &Call, name: &str) -> Option<Typed> {
        let sig = self.sigs.get(alm_core::library::MODULE, name)?.clone();
        // Three names are overloaded by arity: [9.2] gives `write(s)`, `writeLine(s)`
        // and `readLine()` on the standard streams, and [9.3] gives `write(f, s)`,
        // `writeLine(f, s)` and `readLine(f)` on any `File`. Only the stream forms have
        // signatures -- [9.3] is a later slice -- so the file form is left alone rather
        // than reported as the wrong number of arguments for the stream one.
        // Three names have a short form: [9.3] says "`write(s)` means `write(stdout(),
        // s)` and `readLine()` means `readLine(stdin())`". That is one procedure with the
        // stream supplied, not a second procedure, so the signature is the long form and
        // the short one is checked against its parameters after the `File`.
        let short = matches!(name, "write" | "writeLine" | "readLine")
            && call.args.len() + 1 == sig.params.len();
        // And two have a *long* form: [9.3]'s `readLine(f, timeout)` and `readBytes(f, n,
        // timeout)`, "the same reads with a time limit in milliseconds". The limit is an
        // `int` that no signature states, because the untimed forms pass no limit at all
        // (abi §12.1).
        let timed =
            matches!(name, "readLine" | "readBytes") && call.args.len() == sig.params.len() + 1;
        if short {
            self.check_args(call, &sig.params[1..], None);
        } else if timed {
            let mut params = sig.params.clone();
            params.push(crate::sig::Param::Value(self.types.interned("int")));
            self.check_args(call, &params, None);
        } else {
            self.check_args(call, &sig.params, None);
        }
        Some(if sig.has_result {
            sig.result.map_or(Typed::Unknown, Typed::Known)
        } else {
            Typed::Unknown
        })
    }

    /// "A call to a procedure with a result is an expression; as a statement it must be
    /// written `void f(...)`, which discards the result. A call to a procedure without a
    /// result is a statement and cannot be written with `void`" [7.2, 5].
    fn void_rule(&mut self, call: &Call, void: bool) {
        // `None` for a library procedure, whose result-ness is not in the table yet, and
        // for a callee that was not found at all, which is reported elsewhere.
        let Some(has_result) = self.callee_has_result(call) else {
            return;
        };
        if !has_result {
            if void {
                self.diags.error(
                    call.span,
                    format!(
                        "`{}` has no result, so there is nothing for `void` to discard \
                         [7.2]",
                        self.callee_name(&call.callee)
                    ),
                );
            }
            return;
        }
        if !void {
            self.diags.push(
                Diagnostic::error(
                    call.span,
                    format!(
                        "`{}` gives a result, and a result is never discarded by \
                         accident: write `void` before the call to discard it [7.2]",
                        self.callee_name(&call.callee)
                    ),
                )
                .note(call.span, "or use the call in an expression".to_owned()),
            );
        }
    }

    /// Whether the callee gives a result: `Some` only where the signature is known,
    /// which is every user procedure and every procedure parameter [7.2].
    fn callee_has_result(&mut self, call: &Call) -> Option<bool> {
        if let Some(name) = self.library_call(&call.callee) {
            return builtin_has_result(name);
        }
        if call.callee.module.is_none()
            && let Some(crate::sig::Param::Proc { has_result, .. }) =
                self.proc_params.get(&call.callee.name.text)
        {
            return Some(*has_result);
        }
        let module = self.sig_home(call.callee.module.as_ref().map(|m| m.text.as_str()));
        self.sigs
            .get(&module, &call.callee.name.text)
            .map(|s| s.has_result)
    }

    /// `String`, which the library declares as `ref array of char` [3.4].
    ///
    /// (Declared above `builtin_has_result`, which is the free function below.)
    fn predefined_string(&self) -> Typed {
        self.types
            .interned_ref_array_of_char()
            .map_or(Typed::Unknown, Typed::Known)
    }

    /// The module a qualified name means in the **signature** table.
    ///
    /// An instance alias is not a module of the program [4.4]: `Numbers::push` is a
    /// procedure of the instance, and the instance's procedures "exist once per
    /// instance" with the arguments put in, so the table holds them under the instance's
    /// own module name and not the generic module's.
    fn sig_home(&self, written: Option<&str>) -> String {
        let written = written.unwrap_or(self.module);
        self.types
            .instance_module(self.module, written)
            .unwrap_or_else(|| written.to_owned())
    }

    /// The module a qualified name means in the **symbol** table.
    ///
    /// The other direction: the symbol table is built from source, and an instance has no
    /// source of its own, so a name into an instance is looked up in the generic module
    /// that declares it. Which of the two a lookup wants is the difference between asking
    /// *whether* a name exists and asking what its type is.
    fn symbol_home(&self, written: &str) -> String {
        self.symbols
            .modules
            .get(self.module)
            .and_then(|m| m.instances.get(written))
            .map_or_else(|| written.to_owned(), |(generic, _)| generic.clone())
    }

    /// How a callee is written, for a diagnostic.
    fn callee_name(&self, q: &QIdent) -> String {
        match &q.module {
            Some(m) => format!("{}::{}", m.text, q.name.text),
            None => q.name.text.clone(),
        }
    }

    /// A call to a user procedure or to a procedure parameter [7.2]. `None` when the
    /// callee is not one of those, which leaves it to the library path.
    fn user_call(&mut self, call: &Call) -> Option<Typed> {
        // A procedure parameter shadows everything else, as a local does [4.1].
        if call.callee.module.is_none()
            && let Some(p) = self.proc_params.get(&call.callee.name.text).cloned()
        {
            let crate::sig::Param::Proc {
                params,
                result,
                has_result,
            } = p
            else {
                return None;
            };
            self.check_args(
                call,
                &params
                    .iter()
                    .map(|t| crate::sig::Param::Value(*t))
                    .collect::<Vec<_>>(),
                None,
            );
            return Some(if has_result {
                result.map_or(Typed::Unknown, Typed::Known)
            } else {
                Typed::Unknown
            });
        }
        let module = self.sig_home(call.callee.module.as_ref().map(|m| m.text.as_str()));
        let sig = self.sigs.get(&module, &call.callee.name.text)?.clone();
        self.check_args(call, &sig.params, Some(sig.span));
        Some(if sig.has_result {
            sig.result.map_or(Typed::Unknown, Typed::Known)
        } else {
            Typed::Unknown
        })
    }

    /// The arguments of a call to a user procedure: the count exactly, then each one
    /// against its parameter [7.2].
    fn check_args(&mut self, call: &Call, params: &[crate::sig::Param], declared: Option<Span>) {
        if call.args.len() != params.len() {
            let mut d = Diagnostic::error(
                call.span,
                format!(
                    "`{}` takes {} argument{}, and this call gives {} [7.2]",
                    self.callee_name(&call.callee),
                    params.len(),
                    if params.len() == 1 { "" } else { "s" },
                    call.args.len()
                ),
            );
            if let Some(at) = declared {
                d = d.note(at, "declared here".to_owned());
            }
            self.diags.push(d);
            return;
        }
        for (i, (arg, want)) in call.args.iter().zip(params).enumerate() {
            match want {
                crate::sig::Param::Value(want) => {
                    let got = self.expr(arg);
                    self.argument(*want, got, arg, i, declared);
                }
                crate::sig::Param::Proc { .. } => {
                    self.procedure_argument(arg, want, i, declared);
                }
            }
        }
    }

    /// One argument against its parameter [7.2].
    ///
    /// A *variable* argument is an alias for the caller's variable, so in general its
    /// type must be the parameter's exactly: there is no storage into which a converted
    /// value could go. An argument that is not a variable "is evaluated into a temporary,
    /// and the temporary is what is aliased", so the ordinary assignment rules apply.
    ///
    /// **The parameter position is non-owning in both directions** (amendment A-010).
    /// A reference and its tap form may be given to each other's parameter, in either
    /// direction, converted into a temporary that the callee aliases. `ref R` to a
    /// `tap R` parameter takes a tap; `tap R` to a `ref R` parameter takes a **borrow**,
    /// checked once at the call and raising `StaleTap`.
    ///
    /// The second direction was refused, on the grounds of [7.6]'s "a `tap` does not own
    /// its object, so it cannot become an owner". A parameter does not own either [7.2],
    /// so that reason does not reach it — the same over-application as A-009, in the
    /// other direction. Refusing it meant that once anything returned a `tap`, no
    /// procedure in `std` would accept it.
    fn argument(
        &mut self,
        want: Option<TypeId>,
        got: Typed,
        arg: &Expr,
        index: usize,
        declared: Option<Span>,
    ) {
        let Some(want) = want else { return };
        // Either direction between a reference and its tap form, into a temporary. The
        // conversion is why a *variable* may be given: the temporary is what is aliased,
        // not the variable, so there is storage for the converted value.
        if let Typed::Known(g) = got
            && (self.types.taps_the_same(want, g) || self.types.taps_the_same(g, want))
        {
            return;
        }
        let variable = match &arg.kind {
            ExprKind::Designator(d) => self.is_variable(d),
            _ => false,
        };
        if !variable {
            self.assign(Typed::Known(want), got, false, arg.span, arg.span);
            return;
        }
        if let Typed::Known(g) = got
            && g != want
        {
            let mut d = Diagnostic::error(
                arg.span,
                format!(
                    "argument {} is {}, and the parameter is {}: a variable argument is \
                     an alias for the caller's variable, so its type must match exactly \
                     [7.2]",
                    index + 1,
                    self.types.describe(g),
                    self.types.describe(want)
                ),
            );
            if let Some(at) = declared {
                d = d.note(at, "declared here".to_owned());
            }
            self.diags.push(d);
        }
    }

    /// The argument of a procedure parameter: "the name of a procedure whose parameter
    /// and result types match exactly" [7.2].
    fn procedure_argument(
        &mut self,
        arg: &Expr,
        want: &crate::sig::Param,
        index: usize,
        declared: Option<Span>,
    ) {
        let crate::sig::Param::Proc {
            params: want_params,
            result: want_result,
            has_result: want_has,
        } = want
        else {
            return;
        };
        // It must be a bare name, not a call and not an expression.
        let ExprKind::Designator(d) = &arg.kind else {
            self.diags.error(
                arg.span,
                format!(
                    "argument {} must be the name of a procedure: procedures are \
                     second-class, so there is no expression that gives one [7.2]",
                    index + 1
                ),
            );
            return;
        };
        if !d.selectors.is_empty() {
            self.diags.error(
                arg.span,
                "a procedure name takes no fields or elements [7.2]".to_owned(),
            );
            return;
        }
        // Passing a procedure parameter on is allowed: "It can be passed on to another
        // procedure" [7.2].
        if d.base.module.is_none()
            && let Some(p) = self.proc_params.get(&d.base.name.text).cloned()
        {
            if &p != want {
                self.mismatched_procedure(arg.span, index, declared);
            }
            return;
        }
        let module = self.sig_home(d.base.module.as_ref().map(|m| m.text.as_str()));
        let Some(sig) = self.sigs.get(&module, &d.base.name.text).cloned() else {
            // Not a procedure at all. If it is a variable, the type error below says so;
            // if it is nothing, resolution has already reported it.
            if self.locals.contains_key(&d.base.name.text) {
                self.diags.error(
                    arg.span,
                    format!(
                        "argument {} must be the name of a procedure, and `{}` is a \
                         variable [7.2]",
                        index + 1,
                        d.base.name.text
                    ),
                );
            }
            return;
        };
        let got_params: Vec<Option<TypeId>> = sig
            .params
            .iter()
            .map(|p| match p {
                crate::sig::Param::Value(t) => *t,
                // A procedure that itself takes a procedure cannot match a `proctype`,
                // whose parameters are plain types [10].
                crate::sig::Param::Proc { .. } => None,
            })
            .collect();
        let value_params = sig
            .params
            .iter()
            .all(|p| matches!(p, crate::sig::Param::Value(_)));
        if !value_params
            || got_params.len() != want_params.len()
            || got_params != *want_params
            || sig.has_result != *want_has
            || sig.result != *want_result
        {
            self.mismatched_procedure(arg.span, index, declared);
        }
    }

    fn mismatched_procedure(&mut self, at: Span, index: usize, declared: Option<Span>) {
        let mut d = Diagnostic::error(
            at,
            format!(
                "argument {} does not match the declared procedure type: the parameter \
                 and result types must match exactly [7.2]",
                index + 1
            ),
        );
        if let Some(at) = declared {
            d = d.note(at, "declared here".to_owned());
        }
        self.diags.push(d);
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
        let Some(name) = self.library_call(&call.callee) else {
            // Not a library name: a user procedure, or a procedure parameter [7.2].
            return self.user_call(call).unwrap_or(Typed::Unknown);
        };
        let args: Vec<Typed> = call.args.iter().map(|a| self.expr(a)).collect();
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
            // `open(path, mode)` [9.3]. The path is checked against the signature like
            // any `String` argument; the mode is a name the compiler recognises, so it
            // cannot go through `check_args` at all.
            "open" => {
                if !self.arity(call, &[2], "`open(path, mode)`") {
                    return Typed::Unknown;
                }
                let Some(sig) = self.sigs.get(alm_core::library::MODULE, name).cloned() else {
                    return Typed::Unknown;
                };
                // Argument 0 on its own, not through `check_args`: the mode is not an
                // expression, so there is no list of parameters the call matches.
                if let Some(crate::sig::Param::Value(want)) = sig.params.first() {
                    self.argument(*want, args[0], &call.args[0], 0, None);
                }
                self.open_mode(&call.args[1]);
                sig.result.map_or(Typed::Unknown, Typed::Known)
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
            // `spawn(body, args...)` [8.1]. Its rules are about what may cross into
            // another task, so they are checked here and not by a signature.
            "spawn" => self.spawn(call),
            // `self(queue)` and `link(h)` [8.1], [8.2], [8.10]. Both answer a `mailbox of
            // R`, and which `R` is a property of the argument's type: no signature can
            // relate the two, for the reason `send`'s cannot.
            "self" => self.own_mailbox(call, &args),
            "link" => self.link(call, &args),
            // `replyTo(queue)` and `answer(r, m)` [8.2]. Both relate a `reply of R` to a
            // queue or a message, which is the same thing no signature can state.
            "replyTo" => self.reply_to(call, &args),
            // The handle operations of [8.10]. Each takes a `task` -- with or without an
            // `R`, unlike `send` and `link` -- and `ended`, `closing` and `failed` answer
            // a `bool` where `cancel`, `disown` and `awaitEnd` answer nothing.
            // `ended` is two procedures under one name [8.10], [8.12]: `ended(h)` asks
            // about a task and `ended(v)` about a view's owner. Told apart by the
            // argument's type, which is the only thing that distinguishes them -- both
            // take one word and both answer a `bool`.
            "ended" if self.is_view_arg(&args) => self.view_query(call, &args, "ended"),
            "ended" | "closing" | "failed" => self.handle_query(call, &args),
            "cancel" | "disown" | "awaitEnd" => {
                self.handle_act(call, &args);
                Typed::Unknown
            }
            "answer" => self.answer(call, &args),
            // The view operations of [8.12]. Each relates a `view of R` or a
            // `publisher of R` to an `R`, which is the same thing no signature can state.
            "newView" => {
                self.new_view(call, &args);
                Typed::Unknown
            }
            "publish" => {
                self.publish(call, &args);
                Typed::Unknown
            }
            "latest" => self.latest(call, &args),
            "version" => self.view_query(call, &args, "version"),
            "awaitChange" => self.await_change(call, &args),
            // `round()` [9.6]: "the number of the current round as a `Round`", and
            // "`Round` is `fixed(36, 0)`, as `Version` is". Here rather than in the
            // signature table for the reason `version(v)` is: the table names types by
            // `TypeId`, and the id of `fixed(36, 0)` exists only if the program interned
            // it. The other four of [9.6] are `int` throughout and have signatures.
            "round" => {
                self.arity(call, &[0], "`round()`, which takes nothing");
                Typed::number(Num::Fixed { scale: 0 })
            }
            // `send`, `receive` and `await` [8.2]. All three relate the message type to
            // the queue's, which no signature can state: the `R` of `task of R` has to
            // match the `R` of the message, and only the call site knows both.
            "send" => self.send(call, &args),
            "receive" | "await" => self.receive(call, &args),
            // "`len(a)`: length of any array" [9]. Unhidable [4.1], because the language
            // itself relies on it.
            "len" => {
                if !self.arity(call, &[1], "`len(a)`, for any array") {
                    return Typed::Unknown;
                }
                if let Typed::Known(id) = args[0] {
                    let k = self.types.kind(self.types.underlying(id)).clone();
                    if !matches!(
                        k,
                        TypeKind::Array { .. }
                            | TypeKind::RefArray(_)
                            | TypeKind::TapArray(_)
                            | TypeKind::Error
                    ) {
                        self.diags.error(
                            call.args[0].span,
                            format!(
                                "`len` takes an array, and {} is not one [9]",
                                self.types.describe(id)
                            ),
                        );
                    }
                } else if !matches!(args[0], Typed::Unknown) {
                    self.diags.error(
                        call.args[0].span,
                        format!(
                            "`len` takes an array, and {} is not one [9]",
                            self.describe(args[0])
                        ),
                    );
                }
                Typed::number(Num::Int)
            }
            // "`fixedStr(x)`: the decimal text of a `fixed` value with all its scale
            // digits" [9.2]. Polymorphic in the scale, so the compiler checks it [9].
            "fixedStr" => {
                if !self.arity(call, &[1], "`fixedStr(x)`, for a number") {
                    return Typed::Unknown;
                }
                self.number_arg(call, &args, 0, name);
                self.predefined_string()
            }
            // Every other `std` name is an ordinary procedure with an ordinary
            // signature -- the runtime-supplied ones of abi §12, and the rest compiled
            // from `lib/std/std.alm` -- so it is checked and typed from the table like
            // any other call, with `std` as the module. The task, handle and view
            // built-ins have no signature yet and still answer `Unknown`.
            //
            // This arm answered `Unknown` for all of them, which typed `strInt(s)` as
            // nothing. A call in statement position still lowered, because lowering
            // reads the signature itself when the checker has no type; a call *inside*
            // an expression did not, and `total + strInt(line)` was refused with no
            // diagnostic at all. One missing type, two very different symptoms.
            _ => self.library_sig_call(call, name).unwrap_or(Typed::Unknown),
        }
    }

    /// `spawn(body, args...)`: the body is a procedure name, the remaining arguments are
    /// bound to its parameters, and what may be one is restricted [8.1].
    fn spawn(&mut self, call: &Call) -> Typed {
        if call.args.is_empty() {
            self.diags.error(
                call.span,
                "`spawn` takes a task body and then its arguments: `spawn(body, ...)` \
                 [8.1]"
                    .to_owned(),
            );
            return Typed::Unknown;
        }
        // The body is the name of a procedure, as a procedure argument is [7.2].
        let ExprKind::Designator(d) = &call.args[0].kind else {
            self.diags.error(
                call.args[0].span,
                "the first argument of `spawn` is the name of the task body [8.1]".to_owned(),
            );
            return Typed::Unknown;
        };
        let module = self.sig_home(d.base.module.as_ref().map(|m| m.text.as_str()));
        let Some(sig) = self.sigs.get(&module, &d.base.name.text).cloned() else {
            self.diags.error(
                call.args[0].span,
                format!(
                    "`{}` is not a procedure, so it cannot be a task body [8.1]",
                    d.base.name.text
                ),
            );
            return Typed::Unknown;
        };
        if sig.has_result {
            self.diags.push(
                Diagnostic::error(
                    call.args[0].span,
                    "a task body has no result: a task finishes, it does not return a \
                     value to its parent [8.1]"
                        .to_owned(),
                )
                .note(sig.span, "declared here".to_owned()),
            );
        }
        // "If its first parameter has type `inbox of R` ... the task has an inbox and the
        // parameter is bound to it. Otherwise the task has no inbox" [8.1]. The inbox is
        // supplied by the runtime, so the arguments bind to the parameters after it.
        let inbox = sig.params.first().and_then(|p| match p {
            crate::sig::Param::Value(Some(id)) => match self.types.kind(self.types.underlying(*id))
            {
                TypeKind::Inbox(r) => Some(*r),
                _ => None,
            },
            _ => None,
        });
        let bound = if inbox.is_some() { 1 } else { 0 };
        let want = &sig.params[bound.min(sig.params.len())..];
        let given = &call.args[1..];
        if given.len() != want.len() {
            self.diags.push(
                Diagnostic::error(
                    call.span,
                    format!(
                        "`{}` takes {} argument{} after its inbox, and this `spawn` \
                         gives {} [8.1]",
                        d.base.name.text,
                        want.len(),
                        if want.len() == 1 { "" } else { "s" },
                        given.len()
                    ),
                )
                .note(sig.span, "declared here".to_owned()),
            );
            return self.task_of(inbox);
        }
        for (i, (arg, p)) in given.iter().zip(want).enumerate() {
            let crate::sig::Param::Value(Some(want_id)) = p else {
                // A procedure parameter cannot be a `spawn` argument: procedures are
                // second-class and a task body's call graph must be visible [7.2].
                self.diags.error(
                    arg.span,
                    "a task body's procedure parameter cannot be given at `spawn`: \
                     procedures are second-class [7.2, 8.1]"
                        .to_owned(),
                );
                continue;
            };
            let got = self.expr(arg);
            self.spawn_argument(*want_id, got, arg, i + 1, sig.span);
        }
        self.task_of(inbox)
    }

    /// `self(queue)` [8.2]: "returns a `mailbox of R` for the task's own inbox".
    ///
    /// The argument is the task's own `inbox of R` -- which is also the only `inbox` a
    /// program can name, since one "can be used only by the task that owns it" [8.2].
    fn own_mailbox(&mut self, call: &Call, args: &[Typed]) -> Typed {
        if !self.arity(call, &[1], "`self(queue)`, the task's own inbox") {
            return Typed::Unknown;
        }
        let Typed::Known(got) = args[0] else {
            return Typed::Unknown;
        };
        let TypeKind::Inbox(r) = self.types.kind(self.types.underlying(got)) else {
            self.diags.error(
                call.args[0].span,
                format!(
                    "`self(queue)` takes the task's own `inbox of R`, and this is {} [8.2]",
                    self.types.describe(got)
                ),
            );
            return Typed::Unknown;
        };
        self.mailbox_of(*r, call.span)
    }

    /// `link(h)` [8.10]: "return a `mailbox of R` for the child's inbox, to be passed to
    /// `spawn`; only for a `task of R`".
    ///
    /// A `task` without an `R` is the case the table's last clause is for: the body had no
    /// inbox, so there is no queue to hand anyone.
    fn link(&mut self, call: &Call, args: &[Typed]) -> Typed {
        if !self.arity(call, &[1], "`link(h)`, a handle to a task with an inbox") {
            return Typed::Unknown;
        }
        let Typed::Known(got) = args[0] else {
            return Typed::Unknown;
        };
        let r = match self.types.kind(self.types.underlying(got)) {
            TypeKind::Task(Some(r)) => *r,
            TypeKind::Task(None) => {
                self.diags.error(
                    call.args[0].span,
                    "`link(h)` is only for a `task of R`: this task's body has no inbox,                      so there is no queue to give a link to [8.10]"
                        .to_owned(),
                );
                return Typed::Unknown;
            }
            _ => {
                self.diags.error(
                    call.args[0].span,
                    format!(
                        "`link(h)` takes a task handle, and this is {} [8.10]",
                        self.types.describe(got)
                    ),
                );
                return Typed::Unknown;
            }
        };
        self.mailbox_of(r, call.span)
    }

    /// The type `mailbox of R`, if the program writes it anywhere.
    ///
    /// Found and not interned: the checker reads the type table. A program that never
    /// writes `mailbox of R` has nowhere to put this value either -- the only things that
    /// take one are a parameter and a variable, both of which would have written it -- so
    /// a miss is a program that could not have used the result.
    fn mailbox_of(&mut self, r: TypeId, span: Span) -> Typed {
        match self.types.find(&TypeKind::Mailbox(r)) {
            Some(id) => Typed::Known(id),
            None => {
                self.diags.error(
                    span,
                    format!(
                        "this answers a `mailbox of {}`, and the program declares no such                          type: a link has to be given to a parameter or a variable of that                          type [8.2]",
                        self.types.describe(r)
                    ),
                );
                Typed::Unknown
            }
        }
    }

    /// `replyTo(queue)` and `replyTo(queue, n)` [8.2]: an address for answers.
    ///
    /// The queue is the task's own `inbox of R`, as `self`'s is: an answer is a message,
    /// and it arrives in the queue the reply was made from.
    fn reply_to(&mut self, call: &Call, args: &[Typed]) -> Typed {
        if !self.arity(call, &[1, 2], "`replyTo(queue)` or `replyTo(queue, n)`") {
            return Typed::Unknown;
        }
        if call.args.len() == 2 {
            // "with `n` of 1 or more"; a non-constant `n` is checked at run time, where
            // "`n` less than 1 raises `NegativeSize`".
            self.number_arg(call, args, 1, "replyTo");
        }
        let Typed::Known(got) = args[0] else {
            return Typed::Unknown;
        };
        let TypeKind::Inbox(r) = self.types.kind(self.types.underlying(got)) else {
            self.diags.error(
                call.args[0].span,
                format!(
                    "`replyTo` takes the task's own `inbox of R`, and this is {} [8.2]",
                    self.types.describe(got)
                ),
            );
            return Typed::Unknown;
        };
        let r = *r;
        match self.types.find(&TypeKind::Reply(r)) {
            Some(id) => Typed::Known(id),
            None => {
                self.diags.error(
                    call.span,
                    format!(
                        "this answers a `reply of {}`, and the program declares no such \
                         type: a reply has to be given to a parameter, a variable or a \
                         record field of that type [8.2]",
                        self.types.describe(r)
                    ),
                );
                Typed::Unknown
            }
        }
    }

    /// `answer(r, m)` [8.2]: "sends the message `m` to the task that made the reply, as
    /// `send` does, and uses up one of the answers".
    fn answer(&mut self, call: &Call, args: &[Typed]) -> Typed {
        if !self.arity(call, &[2], "`answer(r, m)`, a reply and a message") {
            return Typed::Unknown;
        }
        let Typed::Known(got) = args[0] else {
            return Typed::Unknown;
        };
        let TypeKind::Reply(r) = self.types.kind(self.types.underlying(got)) else {
            self.diags.error(
                call.args[0].span,
                format!(
                    "`answer(r, m)` takes a `reply of R`, and this is {} [8.2]",
                    self.types.describe(got)
                ),
            );
            return Typed::Unknown;
        };
        let want = *r;
        self.message_arg(call, args, 1, want);
        Typed::Unknown
    }

    // -- Views [8.12] ----------------------------------------------------------

    /// Is the first argument a `view of R`? What tells `ended(v)` from `ended(h)`.
    ///
    /// Only a `view`, never a `publisher`: [8.12] gives `ended` a `view` and the owner has
    /// no use for the question -- it is the owner.
    fn is_view_arg(&self, args: &[Typed]) -> bool {
        let Some(Typed::Known(id)) = args.first().copied() else {
            return false;
        };
        matches!(
            self.types.kind(self.types.underlying(id)),
            TypeKind::View(_)
        )
    }

    /// The `R` of a `view of R` or a `publisher of R`, with a diagnostic if it is neither.
    ///
    /// `which` names the end the operation wants, because getting the two the wrong way
    /// round is the mistake this catches: `publish` through a `view` and `latest` of a
    /// `publisher` are both a program that has the ends confused, and naming the one it
    /// wanted is what says which way.
    fn view_end(&mut self, call: &Call, args: &[Typed], at: usize, owner: bool) -> Option<TypeId> {
        let Typed::Known(got) = args[at] else {
            return None;
        };
        let found = match self.types.kind(self.types.underlying(got)) {
            TypeKind::View(r) if !owner => Some(*r),
            TypeKind::Publisher(r) if owner => Some(*r),
            _ => None,
        };
        if found.is_none() {
            let want = if owner { "publisher of R" } else { "view of R" };
            self.diags.error(
                call.args[at].span,
                format!(
                    "`{}` takes a `{want}`, and this is {} [8.12]",
                    call.callee.name.text,
                    self.types.describe(got)
                ),
            );
        }
        found
    }

    /// `newView(pub, v)` [8.12]: "create a pair and assign its two ends to the variables
    /// `pub` and `v`".
    ///
    /// Both arguments are written, so both must be places -- and they must be the two ends
    /// of the *same* `R`, which is the one thing a signature could not have said.
    fn new_view(&mut self, call: &Call, args: &[Typed]) {
        if !self.arity(call, &[2], "`newView(pub, v)`, a publisher and a view") {
            return;
        }
        let publisher = self.view_end(call, args, 0, true);
        let view = self.view_end(call, args, 1, false);
        // Both ends are *written*, so both must be places a program can write to. The
        // same requirement [8.1] puts on a moved `spawn` argument, for the same reason:
        // the call assigns to the variable and an expression is not one.
        for at in 0..2 {
            let variable = match &call.args[at].kind {
                ExprKind::Designator(d) => self.is_variable(d),
                _ => false,
            };
            if !variable {
                self.diags.error(
                    call.args[at].span,
                    "`newView` assigns its two ends to its arguments, so each must be a \
                     variable [8.12]"
                        .to_owned(),
                );
            }
        }
        if let (Some(p), Some(v)) = (publisher, view)
            && self.types.underlying(p) != self.types.underlying(v)
        {
            self.diags.error(
                call.span,
                format!(
                    "`newView` makes the two ends of one view, so they carry the same \
                     record: this publisher carries {} and this view {} [8.12]",
                    self.types.describe(p),
                    self.types.describe(v)
                ),
            );
        }
    }

    /// `publish(pub, root)` [8.12]: "make the graph reachable from the reference `root`
    /// the new version of the view".
    ///
    /// The content rule is [8.12]'s own and stricter than a message's: "A published graph
    /// may contain plain data. It may not contain a `mailbox`, `reply`, `view`, `inbox`,
    /// `publisher`, `task`, `File`, `Listener` or `tap`." `restrict::Use::Published` is
    /// that list.
    fn publish(&mut self, call: &Call, args: &[Typed]) {
        if !self.arity(
            call,
            &[2],
            "`publish(pub, root)`, a publisher and a reference",
        ) {
            return;
        }
        let Some(r) = self.view_end(call, args, 0, true) else {
            return;
        };
        // The same shape as a message's argument: a `ref R`, and not an `R`, because a
        // record is not a value a program can hold [7.6].
        let Typed::Known(got) = args[1] else {
            return;
        };
        let reference = self.types.find(&TypeKind::Ref(r));
        if reference != Some(got) {
            let shown = reference.map_or_else(
                || format!("a reference to {}", self.types.describe(r)),
                |id| self.types.describe(id),
            );
            self.diags.error(
                call.args[1].span,
                format!(
                    "the published graph must be {shown}, which is what this view \
                     carries, and this is {} [8.12]",
                    self.types.describe(got)
                ),
            );
            return;
        }
        if let Some(bad) = crate::restrict::offender(self.types, r, crate::restrict::Use::Published)
        {
            self.diags.error(
                call.args[1].span,
                crate::restrict::why(crate::restrict::Use::Published, &bad),
            );
        }
    }

    /// `latest(v)` [8.12]: "a read-only reference to the current version, or `nil` before
    /// the first one".
    fn latest(&mut self, call: &Call, args: &[Typed]) -> Typed {
        if !self.arity(call, &[1], "`latest(v)`, a view") {
            return Typed::Unknown;
        }
        let Some(r) = self.view_end(call, args, 0, false) else {
            return Typed::Unknown;
        };
        match self.types.find(&TypeKind::Ref(r)) {
            Some(id) => Typed::Known(id),
            None => {
                self.diags.error(
                    call.span,
                    format!(
                        "this answers a reference to {}, and the program declares no such \
                         type: a version has to be given to a variable of that type [8.12]",
                        self.types.describe(r)
                    ),
                );
                Typed::Unknown
            }
        }
    }

    /// `version(v)` and `ended(v)` [8.12]: one view argument, and an answer that does not
    /// depend on `R`.
    ///
    /// The answer is given whether or not the argument checked out, for the reason
    /// `handle_query`'s is: a second error about the `if` around it would name a line that
    /// is not the one to change.
    fn view_query(&mut self, call: &Call, args: &[Typed], name: &str) -> Typed {
        let shape = if name == "version" {
            "`version(v)`, a view"
        } else {
            "`ended(v)`, a view"
        };
        if self.arity(call, &[1], shape) {
            self.view_end(call, args, 0, false);
        }
        if name == "version" {
            // "the number of the current version as a `Version`", which [8.12] makes
            // `fixed(36, 0)`.
            return Typed::number(Num::Fixed { scale: 0 });
        }
        self.find_predefined(TypeKind::Bool)
    }

    /// `awaitChange(v, seen)` [8.12]: "block until the version number is above `seen`, and
    /// return it".
    fn await_change(&mut self, call: &Call, args: &[Typed]) -> Typed {
        if !self.arity(call, &[2], "`awaitChange(v, seen)`, a view and a version") {
            return Typed::number(Num::Fixed { scale: 0 });
        }
        self.view_end(call, args, 0, false);
        // `seen` is a `Version`, which is a `fixed(36, 0)`; an `int` counts as one, since
        // [7.4] makes "an `int` act as a `fixed` of scale 0".
        self.number_arg(call, args, 1, "awaitChange");
        Typed::number(Num::Fixed { scale: 0 })
    }

    /// `ended(h)`, `closing(h)` and `failed(h)` [8.10]: questions about a child.
    ///
    /// The answer is a `bool` whether or not the argument checked out: a second error
    /// about the `if` around it would name a line that is not the one to change.
    fn handle_query(&mut self, call: &Call, args: &[Typed]) -> Typed {
        self.handle_act(call, args);
        self.find_predefined(TypeKind::Bool)
    }

    /// The shared part: one argument, and it has to be a task handle.
    ///
    /// A `task` without an `R` is accepted here where `send` and `link` refuse it: [8.10]
    /// marks only those two "only for a `task of R`", and the rest are about the task
    /// rather than about its queue.
    fn handle_act(&mut self, call: &Call, args: &[Typed]) -> bool {
        let name = &call.callee.name.text;
        if !self.arity(call, &[1], &format!("`{name}(h)`, a handle to a child")) {
            return false;
        }
        let Typed::Known(got) = args[0] else {
            return false;
        };
        if !matches!(
            self.types.kind(self.types.underlying(got)),
            TypeKind::Task(_)
        ) {
            self.diags.error(
                call.args[0].span,
                format!(
                    "`{name}(h)` takes a handle to a child, and this is {} [8.10]",
                    self.types.describe(got)
                ),
            );
            return false;
        }
        true
    }

    /// `send(mb, m)` [8.2]: "takes a `mailbox of R` or a `task of R`".
    ///
    /// The second argument is the message, "a reference to a record of type `R`" -- and
    /// the `R`s must agree. What may be *in* an `R` is not checked here: [8.2]'s rule
    /// about `inbox`, `task`, `tap` and the rest is checked where the queue type is
    /// written, so that the error names the line that has to change rather than every call
    /// that sends one.
    fn send(&mut self, call: &Call, args: &[Typed]) -> Typed {
        if !self.arity(call, &[2], "`send(mb, m)`, a queue and a message") {
            return Typed::Unknown;
        }
        let Some(want) = self.queue_message_type(call, args, 0, "send") else {
            return Typed::Unknown;
        };
        self.message_arg(call, args, 1, want);
        Typed::Unknown
    }

    /// `receive(inbox, m)` and `await(inbox, m)` [8.2].
    ///
    /// Both take the task's own `inbox of R` and a variable of type `ref R`, and both
    /// answer a `bool` -- `receive` "returns true", and `await` blocks until it can. The
    /// variable is assigned to, so it has to be one: a temporary would be written and
    /// thrown away, which for an owning place means the message is leaked.
    fn receive(&mut self, call: &Call, args: &[Typed]) -> Typed {
        let shape = "`receive(inbox, m)`, a queue and a variable";
        if !self.arity(call, &[2], shape) {
            return Typed::Unknown;
        }
        let bool_ = self.find_predefined(TypeKind::Bool);
        let Some(want) = self.queue_message_type(call, args, 0, &call.callee.name.text) else {
            return bool_;
        };
        if !matches!(call.args[1].kind, ExprKind::Designator(_)) {
            self.diags.error(
                call.args[1].span,
                format!(
                    "`{}` assigns the message to its second argument, so it must be a \
                     variable [8.2]",
                    call.callee.name.text
                ),
            );
            return bool_;
        }
        self.message_arg(call, args, 1, want);
        bool_
    }

    /// The `R` of a queue argument: the message type its end carries [8.2].
    ///
    /// `inbox of R` for the receiving end and `mailbox of R` or `task of R` for the
    /// sending end. The three are not interchangeable and the error says which was given:
    /// an `inbox` passed to `send` is a task trying to send to itself through the end it
    /// receives on, which is a different mistake from passing an `int`.
    fn queue_message_type(
        &mut self,
        call: &Call,
        args: &[Typed],
        at: usize,
        what: &str,
    ) -> Option<TypeId> {
        let Typed::Known(id) = args[at] else {
            return None;
        };
        let receiving = what != "send";
        let kind = self.types.kind(self.types.underlying(id)).clone();
        match (&kind, receiving) {
            (TypeKind::Inbox(r), true) => Some(*r),
            (TypeKind::Mailbox(r) | TypeKind::Task(Some(r)), false) => Some(*r),
            _ => {
                let want = if receiving {
                    "an `inbox of R`"
                } else {
                    "a `mailbox of R` or a `task of R`"
                };
                self.diags.error(
                    call.args[at].span,
                    format!(
                        "`{what}` takes {want}, and this is {} [8.2]",
                        self.types.describe(id)
                    ),
                );
                None
            }
        }
    }

    /// The message argument: "a reference to a record of type `R`" [8.2].
    fn message_arg(&mut self, call: &Call, args: &[Typed], at: usize, want: TypeId) {
        let Typed::Known(got) = args[at] else {
            return;
        };
        // A `ref R`, and not an `R`: a message is a reference, and the record itself is not
        // a value a program can hold [7.6].
        let reference = self.types.find(&TypeKind::Ref(want));
        if reference == Some(got) {
            return;
        }
        let shown = reference.map_or_else(
            || format!("a reference to {}", self.types.describe(want)),
            |id| self.types.describe(id),
        );
        self.diags.error(
            call.args[at].span,
            format!(
                "the message must be {shown}, which is what this queue carries, and this \
                 is {} [8.2]",
                self.types.describe(got)
            ),
        );
    }

    /// `task of R` when the body has an inbox of `R`, and `task` when it has none [8.1].
    fn task_of(&self, inbox: Option<TypeId>) -> Typed {
        match inbox {
            Some(r) => self
                .types
                .find(&TypeKind::Task(Some(r)))
                .map_or(Typed::Unknown, Typed::Known),
            None => self
                .types
                .find(&TypeKind::Task(None))
                .map_or(Typed::Unknown, Typed::Known),
        }
    }

    /// One `spawn` argument [8.1].
    fn spawn_argument(&mut self, want: TypeId, got: Typed, arg: &Expr, index: usize, at: Span) {
        let under = self.types.kind(self.types.underlying(want)).clone();
        let exact = |n: &str| {
            format!(
                "argument {index} must be given a value of exactly type {n}, never a \
                 record that contains one [8.1]"
            )
        };
        match &under {
            // "An `inbox` or a `task` cannot be an argument" [8.1].
            TypeKind::Inbox(_) | TypeKind::Task(_) => {
                self.diags.push(
                    Diagnostic::error(
                        arg.span,
                        "an `inbox` or a `task` cannot be a `spawn` argument: an \
                         inbox belongs to its own task, and a task handle is its \
                         parent's [8.1]"
                            .to_owned(),
                    )
                    .note(at, "declared here".to_owned()),
                );
                return;
            }
            // "A parameter of type `mailbox`, `File`, `Listener` or `publisher` must be
            // given an argument of exactly that type" [8.1].
            TypeKind::Mailbox(_) | TypeKind::Publisher(_) | TypeKind::Opaque { .. } => {
                // Type *identity*, not structure after following names. [8.1] says
                // "exactly that type", and [3.5] makes a declared type its own type, so
                // `type Box is mailbox of int;` does not satisfy a `mailbox of int`
                // parameter — the same rule the assignment check applies (A-005).
                // Comparing `underlying` accepted it.
                if let Typed::Known(g) = got
                    && g != want
                {
                    self.diags
                        .error(arg.span, exact(&self.types.describe(want)));
                    return;
                }
                // "A `File`, `Listener` or `publisher` argument must be a variable. It is
                // **moved**" [8.1].
                let movable = matches!(under, TypeKind::Publisher(_) | TypeKind::Opaque { .. });
                let variable = match &arg.kind {
                    ExprKind::Designator(d) => self.is_variable(d),
                    _ => false,
                };
                if movable && !variable {
                    self.diags.error(
                        arg.span,
                        format!(
                            "argument {index} is moved into the new task, so it must be \
                             a variable: the variable becomes `nil` when the call \
                             succeeds [8.1]"
                        ),
                    );
                }
                return;
            }
            _ => {}
        }
        // "Plain data is copied as a message is copied" [8.1], so it must be a type a
        // message may carry [8.2].
        if let Some(bad) =
            crate::restrict::offender(self.types, want, crate::restrict::Use::Message)
        {
            self.diags.error(
                arg.span,
                crate::restrict::why(crate::restrict::Use::Message, &bad),
            );
            return;
        }
        self.argument(Some(want), got, arg, index, Some(at));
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
        // `scaleOf(x)` folds, and only here can it fold for a *variable* `x`: the
        // constant pass runs before the type graph exists. The scales are collected
        // first, because the walk needs the checker and the hook cannot borrow it.
        let scales = self.scale_of_sites(e);
        let value = crate::consts::evaluate_expr_with(
            self.module,
            self.consts,
            e,
            &|arg: &Expr| scales.get(&arg.span).copied(),
            self.diags,
        )?;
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
        // Recorded for lowering, which needs the number and must not fold it again.
        self.folded.insert(e.span, n);
        Some(n as u32)
    }

    /// Type every `scaleOf(x)` in this expression, giving the scale of each argument by
    /// its span.
    ///
    /// [9.5] makes `scaleOf(x)` "the scale of the `fixed` expression `x`, as a constant
    /// `int`", and amendment A-004 is the reason it may fold rather than an exception to
    /// it: the value comes from `x`'s **type**, which is fixed by the program text (see
    /// `consts::evaluate_expr_with`).
    ///
    /// The walk covers every expression form, deliberately. A partial walk would make
    /// `scaleOf` fold in some positions and not others, which is exactly the kind of
    /// difference `almc` would have to reproduce exception for exception.
    fn scale_of_sites(&mut self, e: &Expr) -> BTreeMap<Span, u32> {
        let mut out = BTreeMap::new();
        self.collect_scale_of(e, &mut out);
        out
    }

    fn collect_scale_of(&mut self, e: &Expr, out: &mut BTreeMap<Span, u32>) {
        match &e.kind {
            ExprKind::Call { call, selectors } => {
                for a in &call.args {
                    self.collect_scale_of(a, out);
                }
                for sel in selectors {
                    if let Selector::Index(i) = sel {
                        self.collect_scale_of(i, out);
                    }
                }
                if call.args.len() == 1 && self.library_call(&call.callee) == Some("scaleOf") {
                    // Both forms carry a scale: a declared type has one in the type
                    // graph, and an undeclared number — a literal, or the result of
                    // arithmetic — carries its own [7.4].
                    let scale = match self.expr(&call.args[0]) {
                        Typed::Known(id) => self.types.scale_of(id),
                        Typed::Number(n) => Some(n.num.scale()),
                        Typed::Nil | Typed::Unknown => None,
                    };
                    if let Some(scale) = scale {
                        out.insert(call.args[0].span, scale);
                    }
                }
            }
            ExprKind::Designator(d) => {
                for sel in &d.selectors {
                    if let Selector::Index(i) = sel {
                        self.collect_scale_of(i, out);
                    }
                }
            }
            ExprKind::NewArray { length, .. } => self.collect_scale_of(length, out),
            ExprKind::Not(x) | ExprKind::Negate(x) | ExprKind::Paren(x) => {
                self.collect_scale_of(x, out);
            }
            ExprKind::Binary { left, right, .. } => {
                self.collect_scale_of(left, out);
                self.collect_scale_of(right, out);
            }
            ExprKind::Int { .. }
            | ExprKind::Fixed { .. }
            | ExprKind::Char(_)
            | ExprKind::Str(_)
            | ExprKind::Bool(_)
            | ExprKind::Nil
            | ExprKind::New(_) => {}
        }
    }

    /// The mode argument of `divide` or `rescale`: "a constant naming a mode" [7.4].
    /// The `mode` argument of `open`, which is a name and not a value [9.3].
    ///
    /// `ModeRead`, `ModeWrite` and `ModeAppend` are recognised here, at the call site,
    /// for the reason a rounding mode is: nothing declares them as constants of a type,
    /// and the integer the runtime reads is private between the compiler and the ABI.
    /// The scope rule is repeated for the reason `rounding_mode` repeats it — a module
    /// may declare its own `ModeRead` and hide the library's [4.1].
    fn open_mode(&mut self, e: &Expr) {
        if let ExprKind::Designator(d) = &e.kind
            && d.selectors.is_empty()
            && let Some(reached) = self.library_call(&d.base)
            && alm_core::abi::mode::of(reached).is_some()
        {
            return;
        }
        self.diags.push(
            Diagnostic::error(
                e.span,
                "the mode of `open` is a constant naming an open mode [9.3]".to_owned(),
            )
            .note(
                e.span,
                format!(
                    "the modes are {} [9.3]",
                    alm_core::abi::mode::NAMES.join(", ")
                ),
            ),
        );
    }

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

    /// Can this designator be assigned to at all, reporting if it cannot?
    ///
    /// For an assignment target. The argument positions want the question without the
    /// answer being an error, and ask [`Self::is_variable`] instead: [7.2] permits a
    /// non-variable argument, and copies it into a temporary.
    fn require_variable(&mut self, d: &Designator) -> bool {
        if self.is_variable(d) {
            return true;
        }
        let Some((what, rule, span)) = self.why_not_a_variable(d) else {
            // Resolution has already reported it, or it is a library name.
            return false;
        };
        self.diags.push(
            Diagnostic::error(
                d.span,
                format!(
                    "`{}` is {what}, so it cannot be assigned to {rule}",
                    d.base.name.text
                ),
            )
            .note(span, "declared here".to_owned()),
        );
        false
    }

    /// Is this designator a variable?
    ///
    /// Only a variable is: a parameter, a local, or a field or element reached from
    /// one. [4] has no top-level variables, [4.1] makes a qualified name "never
    /// assigned to", and [4.2] says of a shared value that it "is not a variable and
    /// cannot be assigned to".
    ///
    /// Pure. It used to report as it went, which made it unusable where [7.2] asks the
    /// same question for a different purpose: `fill(Size)` was rejected for assigning to
    /// a constant it never assigned to.
    fn is_variable(&mut self, d: &Designator) -> bool {
        self.why_not_a_variable(d).is_none() && self.names_something(d)
    }

    /// Is this a name the module has at all?
    fn names_something(&mut self, d: &Designator) -> bool {
        let q = &d.base;
        if q.module.is_none() && self.locals.contains_key(&q.name.text) {
            return true;
        }
        let written = q
            .module
            .as_ref()
            .map(|m| m.text.as_str())
            .unwrap_or(self.module);
        let home = self.symbol_home(written);
        let module = home.as_str();
        self.symbols
            .modules
            .get(module)
            .and_then(|names| names.by_name.get(&q.name.text))
            .is_some()
    }

    /// Why this designator is not a variable: what it is, the rule, and where it was
    /// declared. `None` when it *is* a variable, or when it names nothing.
    fn why_not_a_variable(&mut self, d: &Designator) -> Option<(&'static str, &'static str, Span)> {
        let q = &d.base;
        if q.module.is_none() && self.locals.contains_key(&q.name.text) {
            return None;
        }
        let written = q
            .module
            .as_ref()
            .map(|m| m.text.as_str())
            .unwrap_or(self.module);
        let home = self.symbol_home(written);
        let module = home.as_str();
        let Some(symbol) = self
            .symbols
            .modules
            .get(module)
            .and_then(|names| names.by_name.get(&q.name.text))
        else {
            // Not a name this module has: resolution reported it, or it is a library
            // name, which is never a variable either. Either way, nothing to add.
            return None;
        };
        let (what, rule) = match symbol.kind {
            SymbolKind::Const | SymbolKind::GenericConst => ("a constant", "[4]"),
            SymbolKind::EnumName => ("an enumeration name, which is an `int` constant", "[4.1]"),
            SymbolKind::Share => {
                // [4.2] draws a line here that is easy to miss. "A shared name is not a
                // variable and cannot be assigned to. **If its type is a value type** (an
                // `int`, a record, a fixed-length array), an element or field of it
                // cannot be assigned either." So for a share of *reference* type, a write
                // to an element or a field is not a compile error at all: it goes through
                // the reference into the shared region, and "a write to a field or an
                // element of one raises `ReadOnly`. There is no static check."
                //
                // Rejecting it statically made `guide.md`'s own `try ... catch ReadOnly`
                // example uncompilable, which is how this was found.
                if !d.selectors.is_empty()
                    && self
                        .sigs
                        .share(module, &q.name.text)
                        .flatten()
                        .is_some_and(|id| self.types.is_ref(id) || self.types.is_tap(id))
                {
                    return None;
                }
                (
                    "a shared value, which is read-only data and not a variable",
                    "[4.2]",
                )
            }
            SymbolKind::Proc | SymbolKind::GenericProc => ("a procedure", "[4]"),
            SymbolKind::Exception => ("an exception", "[5.1]"),
            SymbolKind::Module => ("an imported module's name", "[4.1]"),
            // Resolution reports a type used as a value.
            SymbolKind::Type | SymbolKind::GenericType => return None,
        };
        Some((what, rule, symbol.span))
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
    /// The borrow clauses of [7.2].
    ///
    /// "A borrow therefore cannot be the source of a move, cannot be stored in a field
    /// or array element, and cannot be returned; where a reference must outlive the
    /// call, assign it to a `tap` and store or return that."
    ///
    /// Read as three cases the sentence lists separately, it says one thing: **a borrow
    /// may not reach an owning place.** A field or an element of `ref` type owns, which
    /// is why those two are named; a local of `ref` type owns just as much, and nothing
    /// would distinguish it. Converting to a `tap` is always allowed and is the escape
    /// the same sentence offers, so the test is on the *target's* kind and not on the
    /// shape of the target. Logged as amendment A-009, since the reference's wording is
    /// narrower than the rule it states the reason for.
    fn borrow_does_not_escape(
        &mut self,
        value: &Expr,
        into: Option<TypeId>,
        how: &str,
        target: Span,
    ) {
        let Some(id) = into else { return };
        if !self.types.is_ref(id) {
            // A `tap` target is the sanctioned way out, and a non-reference target
            // cannot have taken a reference at all.
            return;
        }
        let Some(name) = self.borrowed_name(value) else {
            return;
        };
        self.diags.push(
            Diagnostic::error(
                value.span,
                format!(
                    "`{name}` is a `ref` parameter, so it borrows the caller's object \
                     and cannot be {how} {} [7.2]",
                    self.types.describe(id)
                ),
            )
            .note(
                target,
                "a borrow lasts only for the call; to keep reaching the object \
                 afterwards, assign it to a `tap` and use that [7.2, 7.6]"
                    .to_owned(),
            ),
        );
    }

    /// The name of the `ref` parameter this expression *is*, if it is one.
    ///
    /// Only a bare name. Anything reached through a borrow — `p.next`, `p[0]` — is a
    /// field or an element of the caller's object, which owns in its own right, so
    /// moving out of it is an ordinary move and not an escaping borrow.
    fn borrowed_name(&self, value: &Expr) -> Option<String> {
        let ExprKind::Designator(d) = &value.kind else {
            return None;
        };
        if !d.selectors.is_empty() || d.base.module.is_some() {
            return None;
        }
        self.borrows
            .contains(&d.base.name.text)
            .then(|| d.base.name.text.clone())
    }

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
        let loaded = crate::load::load(&dir.join(files[0].0), &[], None, &mut sources, &mut diags);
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
    fn new_yields_an_owning_reference_of_the_right_type() {
        // [7.6]: "`new` yields an owning reference". This arm said `Unknown` until
        // lowering asked it for a type, so all three of these compiled in silence.
        only(
            "type Cell is record value: int; end;\n\
             proc start()\n  var n: int;\nbegin\n  n := new(Cell);\nend;\n",
            "ref Main::Cell is not a number",
        );
        only(
            "proc start()\n  var b: bool;\nbegin\n  b := new(array of int, 4);\nend;\n",
            "ref array of int cannot be assigned to bool",
        );
        only(
            "proc start()\n  var a: ref array of int;\nbegin\n  \
             a := new(array of int, true);\nend;\n",
            "the length of a new array is an `int`",
        );
        // `new(R)` creates a record, so `R` must be one [7.6].
        only(
            "proc start()\n  var a: ref array of int;\nbegin\n  a := new(int);\nend;\n",
            "`new(R)` creates a record, and int is not a record type",
        );
        // And the ordinary cases still pass, including the `ref array of T` that is
        // written nowhere else in the program — the type graph has to hold it anyway.
        assert!(
            check_one(
                "type Cell is record value: int; end;\n\
                 proc start()\n  var c: ref Cell;\n  var a: ref array of byte;\n\
                 begin\n  c := new(Cell);\n  a := new(array of byte, 16);\nend;\n"
            )
            .is_empty()
        );
    }

    #[test]
    fn an_element_of_a_shared_reference_is_assignable_and_fails_at_run_time() {
        // [4.2] draws the line by the *share's own type*: "A shared name is not a
        // variable and cannot be assigned to. If its type is a value type (an `int`, a
        // record, a fixed-length array), an element or field of it cannot be assigned
        // either." A share of reference type is not in that list, and writing through it
        // "raises `ReadOnly`. There is no static check."
        assert!(
            check_one(
                "share Squares: ref array of int is nil;\n\
                 proc start()\nbegin\n  Squares[3] := 0;\nend;\n"
            )
            .is_empty(),
            "a write through a shared reference is a run-time ReadOnly, not a compile error"
        );
        // The name itself is still not a variable.
        only(
            "share Squares: ref array of int is nil;\n\
             proc start()\nbegin\n  Squares := nil;\nend;\n",
            "is a shared value, which is read-only data and not a variable",
        );
        // And a share of *value* type keeps the static rejection, elements included.
        only(
            "type Point is record x: int; end;\n\
             proc zero(): Point\n  var p: Point;\nbegin\n  return p;\nend;\n\
             share Origin: Point is zero();\n\
             proc start()\nbegin\n  Origin.x := 1;\nend;\n",
            "is a shared value, which is read-only data and not a variable",
        );
    }

    #[test]
    fn a_reference_and_its_tap_form_pass_to_each_others_parameter() {
        // A-010: the parameter position does not own, so neither direction is an
        // ownership question. The `ref`-to-`tap` direction was already accepted — the
        // reference's own search example needs it — and the other was refused on
        // [7.6]'s ownership grounds, which do not reach a parameter.
        assert!(
            check_one(
                "type Cell is record value: int; end;\n\
                 proc byRef(c: ref Cell): int\nbegin\n  return c.value;\nend;\n\
                 proc byTap(c: tap Cell): int\nbegin\n  return c.value;\nend;\n\
                 proc start()\n  var owner: ref Cell;\n  var t: tap Cell;\n  var n: int;\n\
                 begin\n  owner := new(Cell);\n  t := owner;\n  \
                 n := byTap(owner);\n  n := byRef(t);\n  \
                 n := byRef(owner);\n  n := byTap(t);\nend;\n"
            )
            .is_empty()
        );
        // The ownership rule it does *not* weaken: a `tap` still cannot become an owner.
        only(
            "type Cell is record value: int; end;\n\
             proc start()\n  var owner: ref Cell;\n  var t: tap Cell;\n\
             begin\n  owner := t;\nend;\n",
            "a `tap` does not own its object",
        );
        // And an unrelated type is still refused, conversion or not.
        only(
            "type Cell is record value: int; end;\n\
             type Other is record value: int; end;\n\
             proc byRef(c: ref Cell): int\nbegin\n  return c.value;\nend;\n\
             proc start()\n  var o: tap Other;\n  var n: int;\n\
             begin\n  n := byRef(o);\nend;\n",
            "its type must match exactly",
        );
    }

    #[test]
    fn a_tap_cannot_be_sent_received_published_or_shared() {
        // [8.2], [8.12], [4.2]: a `tap` names a slot in one task's heap [7.6], so it is
        // meaningless anywhere the value is copied to another task or built before
        // round 1. Reported where the type is *written*, so the error names the line
        // that has to change.
        only(
            "type Cell is record value: int; end;\n\
             type Msg is record peek: tap Cell; end;\n\
             type Q is inbox of Msg;\n\
             proc start()\nbegin\nend;\n",
            "a message cannot contain tap Main::Cell [8.2]",
        );
        only(
            "type Cell is record value: int; end;\n\
             type Snap is record peek: tap Cell; end;\n\
             type P is publisher of Snap;\n\
             proc start()\nbegin\nend;\n",
            "a published value cannot contain tap Main::Cell [8.12]",
        );
        only(
            "type Cell is record value: int; end;\n\
             share seen: tap Cell is nil;\n\
             proc start()\nbegin\nend;\n",
            "a shared value cannot contain tap Main::Cell [4.2]",
        );
        // Reached through a reference, not only directly: the rule is about the types
        // "directly or through references" [8.2].
        only(
            "type Cell is record value: int; end;\n\
             type Inner is record peek: tap Cell; end;\n\
             type Msg is record deep: ref Inner; end;\n\
             type Q is inbox of Msg;\n\
             proc start()\nbegin\nend;\n",
            "a message cannot contain tap Main::Cell [8.2]",
        );
    }

    #[test]
    fn a_borrow_cannot_be_stored_in_a_field_or_an_element() {
        // [7.2]: "A borrow therefore cannot be the source of a move, cannot be stored in
        // a field or array element, and cannot be returned."
        let d = only(
            "type Cell is record value: int; link: ref Cell; end;\n\
             proc keep(c: ref Cell, into: ref Cell)\nbegin\n  into.link := c;\nend;\n\
             proc start()\nbegin\nend;\n",
            "`c` is a `ref` parameter",
        );
        assert!(d.contains("assign it to a `tap`"), "offer the way out: {d}");

        // An element that *holds* a reference: `ref array of Cell` holds records by
        // value, so it could not have taken one at all.
        only(
            "type Cell is record value: int; end;\n\
             proc keep(c: ref Cell, a: ref array of ref Cell)\nbegin\n  \
             a[0] := c;\nend;\n\
             proc start()\nbegin\nend;\n",
            "`c` is a `ref` parameter",
        );
    }

    #[test]
    fn a_reference_names_a_record_or_a_fixed_length_array() {
        // [3.2]: "References never point to `int`, `bool`, `char`, `byte` or `fixed`
        // values", plus `ir.md` §8.1's other half, that a reference never names another
        // reference. The grammar wants a name after `ref`, so `ref int` is a syntax error
        // and these two slipped through unchecked — and nothing could ever make either
        // non-`nil`, since `new` takes a record or an `array of T`.
        only(
            "type N is int;\n             proc start()\n  var p: ref N;\nbegin\nend;\n",
            "names a record or a fixed-length array, and Main::N is int",
        );
        only(
            "type Buf is ref array of int;\n             proc start()\n  var q: tap Buf;\nbegin\nend;\n",
            "Main::Buf is ref array of int",
        );
    }

    #[test]
    fn a_reference_to_a_record_or_a_fixed_length_array_is_accepted() {
        let d = check_one(
            "type Cell is record value: int; end;\n             type Row is array [4] of int;\n             proc start()\n  var c: ref Cell;\n  var t: tap Cell;\n  var r: ref Row;\n             begin\nend;\n",
        );
        assert!(d.is_empty(), "expected no diagnostics, got {d:#?}");
    }

    #[test]
    fn a_constant_may_be_passed_as_an_argument() {
        // [7.2]: "a non-variable argument is a temporary", so a constant is a perfectly
        // good argument even though every parameter is by reference. Rejected until the
        // predicate that answers "is this a variable?" stopped reporting an error as it
        // answered — `share First: ... is fill(Size);` could not be written at all.
        let d = check_one(
            "const Size is 8;\n             private proc twice(n: int): int\nbegin\n  return n + n;\nend;\n             proc start()\n  var n: int;\nbegin\n  n := twice(Size);\nend;\n",
        );
        assert!(d.is_empty(), "expected no diagnostics, got {d:#?}");
    }

    #[test]
    fn a_share_initializer_is_checked_against_its_declared_type() {
        // [4.2] copies "its result" into the shared region, so the initializer is an
        // expression that has to reach the declared type. Nothing checked it at all
        // until lowering asked for its type and got `Unknown`: a `share` of the wrong
        // type compiled, and a call in one went unchecked.
        only(
            "share Count: int is true;\n             proc start()\nbegin\nend;\n",
            "cannot be assigned to int",
        );
    }

    #[test]
    fn a_call_in_a_share_initializer_is_checked() {
        only(
            "private proc twice(n: int): int\nbegin\n  return n + n;\nend;\n             share Count: int is twice(true);\n             proc start()\nbegin\nend;\n",
            "cannot be assigned to int",
        );
    }

    #[test]
    fn a_borrow_cannot_be_returned() {
        only(
            "type Cell is record value: int; end;\n\
             proc pass(c: ref Cell): ref Cell\nbegin\n  return c;\nend;\n\
             proc start()\nbegin\nend;\n",
            "cannot be returned as",
        );
    }

    #[test]
    fn a_borrow_cannot_be_the_source_of_a_move() {
        // Including into another borrow, which aliases the caller's owning variable and
        // so owns just as much [7.2].
        only(
            "type Cell is record value: int; end;\n\
             proc take(c: ref Cell)\n  var mine: ref Cell;\nbegin\n  mine := c;\nend;\n\
             proc start()\nbegin\nend;\n",
            "cannot be assigned to",
        );
        only(
            "type Cell is record value: int; end;\n\
             proc two(a: ref Cell, b: ref Cell)\nbegin\n  a := b;\nend;\n\
             proc start()\nbegin\nend;\n",
            "cannot be assigned to",
        );
    }

    #[test]
    fn a_borrow_may_become_a_tap_and_the_tap_may_escape() {
        // The escape [7.2] itself offers, and the shape the reference's own search
        // example uses: "to walk a structure without disturbing the caller, assign the
        // parameter to a `tap` local".
        assert!(
            check_one(
                "type Cell is record value: int; link: ref Cell; end;\n\
                 proc find(root: ref Cell, k: int): tap Cell\n  var cur: tap Cell;\n\
                 begin\n  cur := root;\n  return cur;\nend;\n\
                 proc start()\nbegin\nend;\n"
            )
            .is_empty()
        );
        // And directly, without the local.
        assert!(
            check_one(
                "type Cell is record value: int; end;\n\
                 proc pass(c: ref Cell): tap Cell\nbegin\n  return c;\nend;\n\
                 proc start()\nbegin\nend;\n"
            )
            .is_empty()
        );
    }

    #[test]
    fn a_borrow_may_be_passed_on_and_what_it_reaches_may_be_moved() {
        // "passing an argument to it never moves" [7.2] — so handing a borrow to another
        // `ref` parameter is ordinary. And a field reached *through* a borrow is the
        // caller's own owning field, so moving out of it is an ordinary move.
        assert!(
            check_one(
                "type Cell is record value: int; link: ref Cell; end;\n\
                 proc inner(c: ref Cell)\nbegin\n  c.value := 1;\nend;\n\
                 proc outer(c: ref Cell)\n  var mine: ref Cell;\nbegin\n  \
                 inner(c);\n  mine := c.link;\nend;\n\
                 proc start()\nbegin\nend;\n"
            )
            .is_empty()
        );
    }

    #[test]
    fn a_local_ref_may_still_be_moved_and_a_tap_may_be_stored() {
        // The check must not have caught ownership in general: a local owns, and moving
        // one owner to another is what [7.6] is about.
        assert!(
            check_one(
                "type Cell is record value: int; link: ref Cell; end;\n\
                 proc start()\n  var a: ref Cell;\n  var b: ref Cell;\n  var t: tap Cell;\n\
                 begin\n  a := new(Cell);\n  b := a;\n  t := b;\nend;\n"
            )
            .is_empty()
        );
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
    fn a_call_matches_the_signature_in_count_and_in_type() {
        let e = check_one(
            "proc take(a: int, b: bool)\nbegin\nend;\n\
             proc start()\n  var n: int;\nbegin\n  take(n);\nend;\n",
        );
        assert!(e.iter().any(|m| m.contains("takes 2 arguments")), "{e:?}");
        let e = check_one(
            "proc take(a: int)\nbegin\nend;\n\
             proc start()\n  var f: bool;\nbegin\n  take(f);\nend;\n",
        );
        assert!(e.iter().any(|m| m.contains("must match exactly")), "{e:?}");
        // The matching call is accepted.
        assert!(
            check_one(
                "proc take(a: int, b: bool)\nbegin\nend;\n\
                 proc start()\n  var n: int;\n  var f: bool;\nbegin\n  take(n, f);\nend;\n"
            )
            .is_empty()
        );
    }

    #[test]
    fn a_procedure_argument_qualified_by_an_instance_alias_is_still_checked() {
        // [4.4]: "The import name is only a local name for it", so `Inst::cmp` names a
        // procedure of the generic module. The signature table is keyed by the generic
        // module, and the lookup used the *written* qualifier, so it found nothing and
        // produced `Argument::Unknown` — which skips the signature check, so a procedure
        // of the wrong shape was accepted.
        let files = |arg: &str| {
            vec![
                (
                    "Main.alm".to_owned(),
                    format!(
                        "import Inst is Holder(int);\n\
                         import Sorted is Sorter(int, {arg});\n\
                         proc start()\nbegin\nend;\n"
                    ),
                ),
                (
                    "Holder.alm".to_owned(),
                    "generic type T;\n\
                     proc cmp(a: T, b: T): bool\nbegin\n  return true;\nend;\n\
                     proc wrong(a: T): bool\nbegin\n  return true;\nend;\n"
                        .to_owned(),
                ),
                (
                    "Sorter.alm".to_owned(),
                    "generic type A;\ngeneric proc less(a: A, b: A): bool;\n\
                     proc pick(x: A, y: A): A\nbegin\n  \
                     if less(x, y) then\n    return x;\n  end;\n  return y;\nend;\n"
                        .to_owned(),
                ),
            ]
        };
        let run = |arg: &str| {
            let f = files(arg);
            let borrowed: Vec<(&str, &str)> =
                f.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
            check_modules(&borrowed)
        };

        // The right shape, reached through the alias, is accepted.
        let e = run("Inst::cmp");
        assert!(e.is_empty(), "{e:#?}");

        // The wrong shape, reached through the alias, is now caught.
        let e = run("Inst::wrong");
        assert!(
            e.iter()
                .any(|m| m.contains("does not have the declared signature")),
            "a one-parameter procedure is not a two-parameter one: {e:#?}"
        );
    }

    #[test]
    fn every_branch_of_the_instantiation_graph_is_measured() {
        // The walk took the *first* generic instance per module and followed one chain,
        // so a module importing a shallow generic before a deep one had only the shallow
        // branch counted. `Shallow` is imported first here and the deep chain second.
        let mut files = vec![
            (
                "Main.alm".to_owned(),
                "import S is Shallow(int);\nimport I is G0(int);\n\
                 proc start()\nbegin\nend;\n"
                    .to_owned(),
            ),
            (
                "Shallow.alm".to_owned(),
                "generic type T;\nproc u(x: T): T\nbegin\n  return x;\nend;\n".to_owned(),
            ),
        ];
        for i in 0..32 {
            let mut text = "generic type T;\n".to_owned();
            if i + 1 < 32 {
                text.push_str(&format!("import Next is G{}(T);\n", i + 1));
            }
            text.push_str(&format!("proc use{i}(x: T): T\nbegin\n  return x;\nend;\n"));
            files.push((format!("G{i}.alm"), text));
        }
        let borrowed: Vec<(&str, &str)> = files
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        let e = check_modules(&borrowed);
        assert!(
            e.iter().any(|m| m.contains("nest more than 32 deep")),
            "the deep branch must be measured even though a shallow one comes first: \
             {e:#?}"
        );
        // And the chain named is the deep one, not the shallow one.
        assert!(
            e.iter()
                .any(|m| m.contains("G31") && !m.contains("Shallow")),
            "{e:#?}"
        );
    }

    #[test]
    fn a_spawn_argument_must_be_exactly_the_declared_type() {
        // [8.1]: "A parameter of type `mailbox`, `File`, `Listener` or `publisher` must
        // be given an argument of exactly that type". "Exactly" is type identity, and
        // [3.5] makes a declared type its own type, so a name for the same structure is
        // not it. The check compared `underlying`, which accepted a named alias.
        let e = check_one(
            "type Msg is record n: int; end;\n\
             type Box is mailbox of Msg;\n\
             proc body(m: mailbox of Msg)\nbegin\nend;\n\
             proc start()\n  var b: Box;\nbegin\n  void spawn(body, b);\nend;\n",
        );
        assert!(
            e.iter().any(|m| m.contains("exactly type")),
            "a named alias is not the type itself: {e:?}"
        );

        // The type itself is accepted.
        let e = check_one(
            "type Msg is record n: int; end;\n\
             proc body(m: mailbox of Msg)\nbegin\nend;\n\
             proc start()\n  var m: mailbox of Msg;\nbegin\n  \
             void spawn(body, m);\nend;\n",
        );
        assert!(e.is_empty(), "{e:?}");
    }

    #[test]
    fn a_built_ins_result_is_never_discarded_by_accident_either() {
        // `callee_has_result` returned `None` for *every* library name, so `void_rule`
        // skipped the check and `divide(a, b, 2);` compiled in silence against [7.2].
        // The list `builtin_has_result` keeps must stay in step with the arms of
        // `Checker::call` that yield a type; this test is the thing that notices if it
        // does not, so every name on the list is exercised.
        let body = |stmt: &str| {
            format!(
                "proc task1(n: int)\nbegin\nend;\n\
                 proc start()\n  var a: fixed(9,2);\n  var b: fixed(9,2);\n  \
                 var n: int;\n  var s: String;\n  var t: task;\nbegin\n  \
                 a := 1v00;\n  b := 3v00;\n  n := 2;\n  s := \"hi\";\n  {stmt}\nend;\n"
            )
        };
        for call in [
            "divide(a, b, 2)",
            "rescale(a, 2)",
            "strFixed(s, 2)",
            "fromUnits(n, 2)",
            "units(a)",
            "floor(a)",
            "ceiling(a)",
            "truncate(a)",
            "sign(a)",
            "scaleOf(a)",
            "abs(a)",
            "min(a, b)",
            "max(a, b)",
            "power(a, 2)",
            "spawn(task1, n)",
            "len(s)",
            "fixedStr(a)",
        ] {
            let e = check_one(&body(&format!("{call};")));
            assert!(
                e.iter().any(|m| m.contains("write `void`")),
                "{call} as a statement must need `void`: {e:?}"
            );
            // And with `void` it is accepted, so the rule is not simply rejecting it.
            let e = check_one(&body(&format!("void {call};")));
            assert!(e.is_empty(), "void {call}: {e:?}");
        }

        // A library name whose signature is not decided here is still silent rather than
        // guessed at: `writeLine` is ordinary library code (Phase 4), and the task,
        // handle and view calls wait for Phase 6.
        let e = check_one(
            "proc start()\n  var s: String;\nbegin\n  s := \"hi\";\n  \
             writeLine(s);\nend;\n",
        );
        assert!(e.is_empty(), "{e:?}");
    }

    #[test]
    fn a_result_is_never_discarded_by_accident() {
        // [7.2]: a call with a result is an expression; as a statement it needs `void`.
        let e = check_one(
            "proc gives(): int\nbegin\n  return 1;\nend;\n\
             proc start()\nbegin\n  gives();\nend;\n",
        );
        assert!(e.iter().any(|m| m.contains("write `void`")), "{e:?}");
        assert!(
            check_one(
                "proc gives(): int\nbegin\n  return 1;\nend;\n\
                 proc start()\nbegin\n  void gives();\nend;\n"
            )
            .is_empty()
        );
        // And `void` on a procedure without a result has nothing to discard.
        let e =
            check_one("proc plain()\nbegin\nend;\nproc start()\nbegin\n  void plain();\nend;\n");
        assert!(
            e.iter()
                .any(|m| m.contains("nothing for `void` to discard")),
            "{e:?}"
        );
        // A call with no result is not an expression either.
        let e = check_one(
            "proc plain()\nbegin\nend;\n\
             proc start()\n  var n: int;\nbegin\n  n := plain();\nend;\n",
        );
        assert!(
            e.iter().any(|m| m.contains("is a statement and not an")),
            "{e:?}"
        );
    }

    #[test]
    fn return_matches_the_declared_result() {
        let e = check_one("proc gives(): int\nbegin\n  return;\nend;\n");
        assert!(
            e.iter().any(|m| m.contains("`return` needs a value")),
            "{e:?}"
        );
        let e = check_one("proc plain()\nbegin\n  return 1;\nend;\n");
        assert!(e.iter().any(|m| m.contains("takes no value")), "{e:?}");
        let e = check_one("proc gives(): int\nbegin\n  return true;\nend;\n");
        assert!(!e.is_empty(), "a `bool` is not an `int`");
    }

    #[test]
    fn exit_and_next_need_a_loop_and_defer_may_not_be_in_one() {
        let e = check_one("proc start()\nbegin\n  exit;\nend;\n");
        assert!(
            e.iter().any(|m| m.contains("`exit` is only allowed")),
            "{e:?}"
        );
        let e = check_one("proc start()\nbegin\n  next;\nend;\n");
        assert!(
            e.iter().any(|m| m.contains("`next` is only allowed")),
            "{e:?}"
        );
        assert!(
            check_one("proc start()\nbegin\n  while true do\n    exit;\n  end;\nend;\n").is_empty()
        );
        // [5.1]: `defer` inside a `while` would make the count depend on the run.
        let e = check_one(
            "proc plain()\nbegin\nend;\n\
             proc start()\nbegin\n  while true do\n    defer plain();\n  end;\nend;\n",
        );
        assert!(
            e.iter()
                .any(|m| m.contains("cannot appear inside a `while`")),
            "{e:?}"
        );
        assert!(
            check_one("proc plain()\nbegin\nend;\nproc start()\nbegin\n  defer plain();\nend;\n")
                .is_empty()
        );
    }

    #[test]
    fn a_nameless_handler_must_be_last() {
        let e = check_one(
            "exception Boom;\nproc start()\nbegin\n  try\n  catch do\n  catch Boom do\n  end;\nend;\n",
        );
        assert!(
            e.iter().any(|m| m.contains("must be the last handler")),
            "{e:?}"
        );
        assert!(
            check_one(
                "exception Boom;\nproc start()\nbegin\n  try\n  catch Boom do\n  catch do\n  end;\nend;\n"
            )
            .is_empty()
        );
    }

    #[test]
    fn a_procedure_parameter_takes_a_procedure_name_that_matches_exactly() {
        let ok = "proc less(a: int, b: int): bool\nbegin\n  return a < b;\nend;\n\
                  proc sort(cmp: proc(int, int): bool)\nbegin\nend;\n";
        assert!(check_one(&format!("{ok}proc start()\nbegin\n  sort(less);\nend;\n")).is_empty());
        // A mismatched signature.
        let e = check_one(&format!(
            "{ok}proc other(a: int): bool\nbegin\n  return true;\nend;\n\
             proc start()\nbegin\n  sort(other);\nend;\n"
        ));
        assert!(e.iter().any(|m| m.contains("match exactly")), "{e:?}");
        // A variable is not a procedure.
        let e = check_one(&format!(
            "{ok}proc start()\n  var n: int;\nbegin\n  sort(n);\nend;\n"
        ));
        assert!(e.iter().any(|m| m.contains("name of a procedure")), "{e:?}");
    }

    #[test]
    fn instantiations_nest_at_most_thirty_two_deep() {
        // [4.4]: "Instantiations can nest at most 32 deep. A chain that goes deeper is a
        // compile error that names the chain." The chain counted is the one from the
        // module the instance is written in, so `Main` plus 32 generics is the limit.
        let chain = |n: usize| {
            let mut files = vec![(
                "Main.alm".to_owned(),
                "import I is G0(int);
proc start()
begin
end;
"
                .to_owned(),
            )];
            for i in 0..n {
                let mut text = "generic type T;
"
                .to_owned();
                if i + 1 < n {
                    text.push_str(&format!(
                        "import Next is G{}(T);
",
                        i + 1
                    ));
                }
                text.push_str(&format!(
                    "proc use{i}(x: T): T
begin
  return x;
end;
"
                ));
                files.push((format!("G{i}.alm"), text));
            }
            let borrowed: Vec<(&str, &str)> = files
                .iter()
                .map(|(a, b)| (a.as_str(), b.as_str()))
                .collect();
            check_modules(&borrowed)
        };
        // Thirty-two generics under `Main` is a chain of 33 names, which is one too deep.
        let e = chain(32);
        assert!(
            e.iter().any(|m| m.contains("nest more than 32 deep")),
            "{e:?}"
        );
        // The diagnostic names the chain, which is the part of the rule worth pinning.
        assert!(
            e.iter()
                .any(|m| m.contains("Main -> G0 -> G1") && m.contains("G31")),
            "{e:?}"
        );
        // One shallower is accepted.
        assert!(
            !chain(31)
                .iter()
                .any(|m| m.contains("nest more than 32 deep")),
            "{:?}",
            chain(31)
        );
    }

    #[test]
    fn an_opaque_type_parameter_refuses_every_operation_four_four_names() {
        // [4.4]: a value of type `T` "cannot be compared with `=`, ordered, used in
        // arithmetic, compared with `nil`, indexed or have fields selected", and `=` is
        // rejected on records that contain one.
        let e = check_one(
            "generic type T;\ntype Box is record v: T; end;\n\
             proc bad(a: T, b: T, bx: Box): bool\n  var n: int;\nbegin\n  \
             if a = b then end;\n  if a < b then end;\n  n := a + b;\n  \
             if a ~ nil then end;\n  n := a[0];\n  n := a.v;\n  if bx = bx then end;\n  \
             return true;\nend;\n",
        );
        for want in [
            "`=` is not defined on",
            "`<` works on numbers",
            "`+` works on numbers",
            "is not a reference, a mailbox or a view",
            "cannot be indexed",
            "has no fields",
        ] {
            assert!(
                e.iter().any(|m| m.contains(want)),
                "missing {want:?}: {e:?}"
            );
        }
        assert!(
            e.iter().any(|m| m.contains("it contains Main::T")),
            "a record containing T: {e:?}"
        );
    }

    #[test]
    fn len_takes_an_array_and_gives_an_int() {
        assert!(
            check_one(
                "proc start()\n  var a: ref array of int;\n  var n: int;\nbegin\n  \
                 n := len(a);\nend;\n"
            )
            .is_empty()
        );
        let e = check_one("proc start()\n  var n: int;\nbegin\n  n := len(n);\nend;\n");
        assert!(
            e.iter().any(|m| m.contains("`len` takes an array")),
            "{e:?}"
        );
    }

    #[test]
    fn spawn_checks_its_body_and_its_arguments() {
        let body = "type M is record x: int; end;\n\
                    proc worker(queue: inbox of M, n: int)\nbegin\nend;\n";
        assert!(
            check_one(&format!(
                "{body}proc start()\n  var h: task of M;\n  var n: int;\nbegin\n  \
                 h := spawn(worker, n);\nend;\n"
            ))
            .is_empty()
        );
        // The count is after the inbox, which the runtime supplies [8.1].
        let e = check_one(&format!(
            "{body}proc start()\n  var h: task of M;\nbegin\n  h := spawn(worker);\nend;\n"
        ));
        assert!(e.iter().any(|m| m.contains("after its inbox")), "{e:?}");
        // "An `inbox` or a `task` cannot be an argument" [8.1].
        let e = check_one(
            "type M is record x: int; end;\n\
             proc worker(a: inbox of M)\nbegin\nend;\n\
             proc outer(queue: inbox of M)\nbegin\n  void spawn(worker, queue);\nend;\n",
        );
        assert!(!e.is_empty(), "an inbox as a second argument: {e:?}");
        // A task body has no result [8.1].
        let e = check_one(
            "proc gives(): int\nbegin\n  return 1;\nend;\n\
             proc start()\nbegin\n  void spawn(gives);\nend;\n",
        );
        assert!(
            e.iter().any(|m| m.contains("a task body has no result")),
            "{e:?}"
        );
    }

    #[test]
    fn a_message_a_published_value_and_a_shared_value_refuse_what_cannot_travel() {
        // [8.2]: a message may not contain a `mailbox`; [8.12] nor a `reply`; [4.2] the
        // shared value must satisfy both.
        let e = check_one(
            "type M is record x: int; end;\n\
             type Bad is record mb: mailbox of M; end;\n\
             type Q is inbox of Bad;\nproc start()\nbegin\nend;\n",
        );
        assert!(
            e.iter().any(|m| m.contains("a message cannot contain")),
            "{e:?}"
        );
        let e = check_one(
            "type M is record x: int; end;\n\
             type Bad is record r: reply of M; end;\n\
             type V is view of Bad;\nproc start()\nbegin\nend;\n",
        );
        assert!(
            e.iter()
                .any(|m| m.contains("a published value cannot contain")),
            "{e:?}"
        );
        // A `tap` cannot be in any of them [7.6].
        let e = check_one(
            "type M is record x: int; end;\n\
             type Bad is record t: tap M; end;\n\
             type Q is inbox of Bad;\nproc start()\nbegin\nend;\n",
        );
        assert!(e.iter().any(|m| m.contains("cannot contain tap")), "{e:?}");
    }

    #[test]
    fn start_has_one_of_four_forms() {
        assert!(check_one("proc start()\nbegin\nend;\n").is_empty());
        assert!(check_one("proc start(): int\nbegin\n  return 0;\nend;\n").is_empty());
        assert!(
            check_one(
                "type M is record x: int; end;\n\
                 proc start(queue: inbox of M)\nbegin\nend;\n"
            )
            .is_empty()
        );
        let e = check_one("proc start(): bool\nbegin\n  return true;\nend;\n");
        assert!(
            e.iter().any(|m| m.contains("`start` gives an `int`")),
            "{e:?}"
        );
        let e = check_one("proc start(n: int)\nbegin\nend;\n");
        assert!(
            e.iter()
                .any(|m| m.contains("only parameter may be an `inbox of R`")),
            "{e:?}"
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
    fn scale_of_supplies_a_scale() {
        // [9.5]: `scaleOf(x)` is "the scale of the `fixed` expression `x`, as a constant
        // `int`". Amendment A-004 rejects calls in constant expressions because a
        // call's value "would come from executing something"; `scaleOf` reads `x`'s
        // type, which the program text fixes, so it folds. QUESTIONS.md §8.

        // The case that motivated it: a scale taken from another variable's type.
        let e = check_one(
            "proc start()\n  var a: fixed(9,2);\n  var b: fixed(9,4);\n  \
             var w: fixed(9,4);\nbegin\n  w := rescale(a, scaleOf(b));\nend;\n",
        );
        assert!(e.is_empty(), "{e:?}");

        // It is a *value*, so arithmetic on it still folds.
        let e = check_one(
            "proc start()\n  var a: fixed(9,2);\n  var b: fixed(9,2);\n  \
             var w: fixed(9,4);\nbegin\n  w := rescale(a, scaleOf(b) + 2);\nend;\n",
        );
        assert!(e.is_empty(), "{e:?}");

        // The *value* of the scale is not observable in the checker: it changes the
        // result type, and a `fixed` of any scale may be assigned to a `fixed` of any
        // other — that is a rounding step, and `LostPrecision` at run time [7.4]. So
        // `Types::scale_of` is pinned directly (`types.rs::the_scale_of_a_number_type`),
        // and lowering will pin the arithmetic in Phase 3.
        //
        // The two paths cannot be contrasted by putting a *variable* in a `const`: name
        // resolution rejects a non-constant name in a constant expression before the
        // evaluator sees it (`resolve.rs::a_name_must_denote_the_right_kind_of_thing`).
        // Acceptance above is itself the evidence that the type hook fired: `scaleOf(b)`
        // of a variable has no constant value for the constant pass to find.

        // A `share` value has a type, so its scale is readable in a scale argument
        // [4.2]. Until the signature table carried share types, a share read was
        // `Typed::Unknown` and every use of one went unchecked.
        let e = check_one(
            "share S: fixed(9,4) is 1v5000;\nproc start()\n  var a: fixed(9,2);\n  \
             var w: fixed(9,4);\nbegin\n  w := rescale(a, scaleOf(S));\nend;\n",
        );
        assert!(e.is_empty(), "{e:?}");

        // In a `const`, where there is no type graph yet, a constant argument still has
        // a scale of its own.
        let e = check_one(
            "const Places is scaleOf(1v50);\nproc start()\n  var a: fixed(9,2);\n  \
             var w: fixed(9,2);\nbegin\n  w := rescale(a, Places);\nend;\n",
        );
        assert!(e.is_empty(), "{e:?}");

        // "`int` behaves as a `fixed` of scale 0" [7.4].
        let e = check_one(
            "const Zero is scaleOf(7);\nproc start()\n  var a: fixed(9,2);\n  \
             var w: fixed(9,0);\nbegin\n  w := rescale(a, Zero);\nend;\n",
        );
        assert!(e.is_empty(), "{e:?}");

        // Hiding, and the fact that no *other* call folds, are constant-stage facts:
        // see `consts.rs::scale_of_is_the_one_call_that_folds`.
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
