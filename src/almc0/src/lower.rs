//! Lowering: a checked program to the IR of `documentation/ir.md`.
//!
//! The output is the **self-hosting boundary** (ADR-008): `almc`, once written, must
//! produce the same bytes from the same source, so every choice here has to be a
//! function of the program text and nothing else.
//!
//! Three things shape the code more than anything else.
//!
//! **Every operand is a place.** There is no value stack and no registers, because
//! [7.2] makes a parameter a true alias of the caller's variable — "assignments through
//! them take effect in program order" — which is only representable if a parameter
//! *is* the caller's storage rather than a copy of it. A temporary is therefore a frame
//! slot like any other, and lowering's main bookkeeping job is handing them out.
//!
//! **Charges are observable.** One site per event of [8.4], never coalesced (ADR-005):
//! folding a block's charges into one subtraction moves the yield point, which moves the
//! round a following `send` lands in. So the charge instructions are part of the
//! program's answers, not of its speed.
//!
//! **Snippets are a deliverable.** [7.5] requires the *source text* of the failing
//! expression in a report, and the source file is absent at run time, so each procedure
//! carries its own table of snippet strings (`ir.md` §6).

use std::collections::BTreeMap;

use alm_core::diag::{Diagnostics, SourceMap};
use alm_core::ir;
use alm_core::span::Span;
use alm_core::steps;

use crate::ast::{
    BinOp, Call, Decl, DeclKind, Designator, Expr, ExprKind, ParamType, Selector, Stmt, StmtKind,
};
use crate::check::{Facts, Num, Typed};
use crate::load::Loaded;
use crate::types::{TypeId, TypeKind, Types};

/// Lower a whole program.
///
/// `None` when something in it is not lowered yet, which is reported as a diagnostic
/// rather than quietly producing a short artifact. An artifact that is missing a
/// procedure would still verify, still serialize and still compare equal to itself,
/// so the only place this can be caught is here.
pub fn lower(
    loaded: &Loaded,
    types: &Types,
    consts: &crate::consts::Consts,
    facts: &Facts,
    sources: &SourceMap,
    options: &alm_core::options::Options,
    diags: &mut Diagnostics,
) -> Option<ir::Program> {
    let mut l = Lowering {
        types,
        consts,
        facts,
        sources,
        diags,
        ir_types: ir::Types::default(),
        constants: ir::Constants::default(),
        translated: BTreeMap::new(),
        record_names: record_names(types),
        shares: share_names(loaded),
        declared_exceptions: declared_exceptions(loaded),
        main: loaded.modules[loaded.main].name.clone(),
        generic_modules: loaded
            .modules
            .iter()
            .filter(|m| m.program.as_ref().is_some_and(|p| !p.generics.is_empty()))
            .map(|m| m.name.clone())
            .collect(),
        instance: None,
        at: first_span(loaded),
        failed: false,
    };
    // Every record first, declared before any is defined: a record that holds a
    // `ref` to itself needs its own id before its fields can be interned
    // (`ir.md` §8.1).
    l.declare_records();

    let mut modules = Vec::new();
    for m in &loaded.modules {
        let Some(program) = &m.program else { continue };
        // A generic module is emitted once per instance, below, and never as itself.
        if !program.generics.is_empty() {
            continue;
        }
        let mut procedures = Vec::new();
        let mut exceptions = Vec::new();
        let mut shares = Vec::new();
        for decl in &program.decls {
            l.at = decl.span;
            match &decl.kind {
                DeclKind::Proc { .. } => {
                    if let Some(p) = l.procedure(&m.name, &m.name, decl) {
                        procedures.push(p);
                    }
                }
                DeclKind::Exception { name, .. } => exceptions.push(name.text.clone()),
                DeclKind::Share { name, ty, value } => {
                    if let Some(share) = l.share(&m.name, &m.name, name, ty, value) {
                        shares.push(share);
                    }
                }
                _ => {}
            }
        }
        modules.push(ir::Module {
            name: m.name.clone(),
            shares,
            procedures,
            exceptions,
        });
    }

    // One copy of each generic module per instance [4.4]. The source module is the same
    // every time; what changes is the name it is emitted under and the arguments put into
    // every type it mentions.
    for n in 0..types.instances.len() {
        let Some(entry) = types.instances.get(n).cloned() else {
            continue;
        };
        let Some(m) = loaded.modules.iter().find(|m| m.name == entry.generic) else {
            continue;
        };
        let Some(program) = &m.program else { continue };
        l.instance = Some(n);
        let emitted = types.instances.module_name(n);
        let mut procedures = Vec::new();
        let mut exceptions = Vec::new();
        let mut shares = Vec::new();
        for decl in &program.decls {
            l.at = decl.span;
            match &decl.kind {
                DeclKind::Proc { .. } => {
                    if let Some(p) = l.procedure(&m.name, &emitted, decl) {
                        procedures.push(p);
                    }
                }
                DeclKind::Exception { name, .. } => exceptions.push(name.text.clone()),
                DeclKind::Share { name, ty, value } => {
                    if let Some(share) = l.share(&m.name, &emitted, name, ty, value) {
                        shares.push(share);
                    }
                }
                _ => {}
            }
        }
        modules.push(ir::Module {
            name: emitted,
            shares,
            procedures,
            exceptions,
        });
    }
    l.instance = None;

    if l.failed {
        // The invariant this enforces: lowering never refuses in silence. Thirteen sites
        // set `failed` when a helper returns `None`, each on the understanding that the
        // helper reported — and two of them, in the selector walk, did not, so `almc0`
        // exited 0 having written nothing. That is the one outcome a lowering gate cannot
        // tell from success, and it cost a bisection to find.
        //
        // Both are fixed at the source, but checking the invariant here is what keeps it
        // true: a helper added later that forgets to report turns into a loud internal
        // error rather than a silent exit, without anyone having to remember this rule.
        if !l.diags.has_errors() {
            let at = l.at;
            l.diags.error(
                at,
                "internal error: almc0 refused to lower this program without saying why; \
                 this is a bug in the compiler, not in the program"
                    .to_owned(),
            );
        }
        return None;
    }
    Some(ir::Program {
        types: l.ir_types,
        constants: l.constants,
        modules,
        main: loaded.modules[loaded.main].name.clone(),
        options: options.clone(),
    })
}

/// `almc0` keeps a record's name on the `Named` that declares it, while the IR keeps it
/// on the record itself, because the IR identifies a record by `module::name` so that it
/// can refer to itself (`ir.md` §8.1). This recovers the pairing.
/// A span to fall back on before any declaration has been reached: the main module's
/// first declaration, which exists because [4.1] requires `start`.
fn first_span(loaded: &Loaded) -> Span {
    loaded.modules[loaded.main]
        .program
        .as_ref()
        .and_then(|p| p.decls.first())
        .map(|d| d.span)
        .unwrap_or_else(|| Span::new(alm_core::span::SourceId(0), 0, 0))
}

/// Each module's `share` names, in declaration order.
///
/// `shared m k` names a share by *index*, and the index is its position in the order
/// [4.2] builds them in — "a module's own shared values are built from the top down".
/// Carrying the names lets a read be turned into that index without a second traversal,
/// and keeps the index a function of the source text (ADR-008).
fn share_names(loaded: &Loaded) -> BTreeMap<String, Vec<String>> {
    let mut out = BTreeMap::new();
    for m in &loaded.modules {
        let Some(program) = &m.program else { continue };
        let names: Vec<String> = program
            .decls
            .iter()
            .filter_map(|d| match &d.kind {
                DeclKind::Share { name, .. } => Some(name.text.clone()),
                _ => None,
            })
            .collect();
        out.insert(m.name.clone(), names);
    }
    out
}

fn record_names(types: &Types) -> BTreeMap<TypeId, (String, String)> {
    let mut out = BTreeMap::new();
    for i in 0..types.len() {
        let id = TypeId(i as u32);
        if let TypeKind::Named {
            module,
            name,
            underlying,
        } = types.kind(id)
            && matches!(types.kind(*underlying), TypeKind::Record { .. })
        {
            out.entry(*underlying)
                .or_insert_with(|| (module.clone(), name.clone()));
        }
    }
    out
}

fn declared_exceptions(loaded: &Loaded) -> std::collections::BTreeSet<(String, String)> {
    let mut out = std::collections::BTreeSet::new();
    for m in &loaded.modules {
        let Some(program) = &m.program else { continue };
        for decl in &program.decls {
            if let DeclKind::Exception { name, .. } = &decl.kind {
                out.insert((m.name.clone(), name.text.clone()));
            }
        }
    }
    out
}

struct Lowering<'a, 'd> {
    types: &'a Types,
    consts: &'a crate::consts::Consts,
    facts: &'a Facts,
    sources: &'a SourceMap,
    diags: &'d mut Diagnostics,
    ir_types: ir::Types,
    constants: ir::Constants,
    /// `almc0` type id to IR type id.
    translated: BTreeMap<TypeId, ir::TypeId>,
    record_names: BTreeMap<TypeId, (String, String)>,
    /// Each module's `share` names in declaration order, which is the order they are
    /// built in [4.2] and therefore the index `shared m k` names.
    shares: BTreeMap<String, Vec<String>>,
    /// `(module, name)` of every exception the program declares [4.1].
    declared_exceptions: std::collections::BTreeSet<(String, String)>,
    /// The main module's name, so that `start`'s `return` can be told from any other
    /// [9.1]. Only the main module may declare `start`, which the loader checks.
    main: String,
    /// The generic modules of the program [4.4]. They are not emitted: "the types,
    /// exceptions, shared values and procedures of an instance exist once per instance",
    /// so what is emitted is one copy per instance, and the module itself would be a copy
    /// with its parameters still in it.
    generic_modules: std::collections::BTreeSet<String>,
    /// The instance being emitted, if one is [4.4]. Every type read out of the checker's
    /// facts is substituted through it: the module was checked once, with its parameters
    /// opaque, so its facts name the parameters and not the arguments.
    instance: Option<usize>,
    /// The declaration being lowered, for the two refusals that have no span of their
    /// own: a type is interned by id, and an id carries no position.
    at: Span,
    failed: bool,
}

impl Lowering<'_, '_> {
    /// Report a construct this slice does not lower, and refuse to emit an artifact.
    ///
    /// Not a `todo!()`: a panic in the compiler says nothing about which program
    /// triggered it, and the conformance corpus is full of programs that will reach
    /// these until the rest of Phase 3 lands.
    fn not_yet(&mut self, at: Span, what: &str) {
        self.failed = true;
        self.diags.error(
            at,
            format!(
                "almc0 does not lower {what} yet; the IR for it is specified in documentation/ir.md"
            ),
        );
    }

    /// Report that lowering could not proceed, and refuse to emit an artifact.
    ///
    /// Distinct from [`Self::not_yet`]: that one names a construct the slice has not
    /// reached, this one means something the checker should have made impossible. Both
    /// must say *something*, because a lowering that gives up in silence produces a
    /// short artifact that still verifies, still serializes and still equals itself — so
    /// nothing downstream can notice.
    /// Refuse, where there is no span to point at.
    ///
    /// A type is interned by id, and an id carries no position, so the two cases that
    /// can only be noticed here have nowhere to point. Reported all the same: a silent
    /// `failed` is a compiler that exits 0 having written nothing, which is the one
    /// outcome a lowering gate cannot distinguish from success.
    fn gave_up_without_a_span(&mut self, what: &str) {
        self.failed = true;
        let at = self.at;
        self.diags
            .error(at, format!("almc0 could not lower this: {what}"));
    }

    fn gave_up(&mut self, at: Span, what: &str) {
        self.failed = true;
        self.diags
            .error(at, format!("almc0 could not lower this: {what}"));
    }

    // -- Types -----------------------------------------------------------

    fn declare_records(&mut self) {
        // In id order, which is the order the type builder interned them in, so the IR
        // table's order is a function of the program text (ADR-008).
        for i in 0..self.types.len() {
            let id = TypeId(i as u32);
            if let TypeKind::Record { module, .. } = self.types.kind(id)
                && !self.generic_modules.contains(module)
            {
                let (module, name) = self.record_name(id);
                let ir_id = self.ir_types.declare_record(&module, &name);
                self.translated.insert(id, ir_id);
            }
        }
        // And now their fields, which may refer back to any of them.
        for i in 0..self.types.len() {
            let id = TypeId(i as u32);
            let TypeKind::Record { fields, module } = self.types.kind(id) else {
                continue;
            };
            if self.generic_modules.contains(module) {
                continue;
            }
            let fields = fields.clone();
            let mut out = Vec::with_capacity(fields.len());
            let mut offset = 1; // Past the header word [8.4].
            for f in &fields {
                let ty = self.ty(f.ty);
                out.push(ir::Field {
                    name: f.name.clone(),
                    ty,
                    offset,
                });
                offset += self.ir_types.units(ty);
            }
            let ir_id = self.translated[&id];
            self.ir_types.define_record(ir_id, out);
        }
    }

    /// The id of a type as it is written in a declaration.
    fn written(&self, module: &str, ty: &crate::ast::Type) -> Option<TypeId> {
        crate::types::Lookup {
            module,
            types: self.types,
            consts: self.consts,
        }
        .resolve(ty)
    }

    /// The IR type of a written `proc(...)` parameter [7.2].
    ///
    /// Not an `almc0` type: a procedure is not a type of the language -- it cannot be
    /// declared, named or written anywhere but a parameter list -- so the type graph has
    /// no entry for one and this interns the IR's directly. An unresolvable parameter
    /// type stays `None`, as it does in the signature table: it has been reported, and
    /// `None` matches anything rather than producing a second error at every call.
    fn procedure_type(&mut self, module: &str, ty: &ParamType) -> Option<ir::TypeId> {
        let ParamType::Proc { params, result, .. } = ty else {
            return None;
        };
        let params: Vec<Option<ir::TypeId>> = params
            .iter()
            .map(|t| self.written(module, t).map(|id| self.ty(id)))
            .collect();
        let has_result = result.is_some();
        let result = result
            .as_ref()
            .and_then(|t| self.written(module, t))
            .map(|id| self.ty(id));
        Some(self.ir_types.intern(ir::IrType::Procedure {
            params,
            result,
            has_result,
        }))
    }

    fn record_name(&self, id: TypeId) -> (String, String) {
        self.record_names.get(&id).cloned().unwrap_or_else(|| {
            // A record with no `Named` above it cannot be written in Alúma: [3.3] has
            // no anonymous record type. Named by its id so that the artifact stays a
            // function of the program rather than carrying a placeholder that two
            // compilers might spell differently.
            let TypeKind::Record { module, .. } = self.types.kind(id) else {
                unreachable!("only called for a record")
            };
            (module.clone(), format!("#{}", id.0))
        })
    }

    /// Translate an `almc0` type to an IR type.
    fn ty(&mut self, id: TypeId) -> ir::TypeId {
        // The generic module was checked once [4.4], so its facts name its parameters.
        // This is where the instance's arguments go in, and it is the only place: every
        // type the IR holds comes through here.
        let id = match self.instance {
            Some(n) => self.types.substituted(n, id).unwrap_or(id),
            None => id,
        };
        if let Some(got) = self.translated.get(&id) {
            return *got;
        }
        let kind = self.types.kind(id).clone();
        let translated = match kind {
            TypeKind::Int => ir::IrType::Int,
            TypeKind::Bool => ir::IrType::Bool,
            TypeKind::Char => ir::IrType::Char,
            TypeKind::Byte => ir::IrType::Byte,
            TypeKind::Fixed { precision, scale } => ir::IrType::Fixed { precision, scale },
            TypeKind::Named {
                module,
                name,
                underlying,
            } => {
                let u = self.ty(underlying);
                ir::IrType::Named {
                    module,
                    name,
                    underlying: u,
                }
            }
            TypeKind::Record { .. } => unreachable!("every record was declared up front"),
            TypeKind::Array { length, element } => {
                let e = self.ty(element);
                ir::IrType::Array { length, element: e }
            }
            TypeKind::Ref(t) => ir::IrType::Ref(self.ty(t)),
            TypeKind::Tap(t) => ir::IrType::Tap(self.ty(t)),
            TypeKind::RefArray(t) => ir::IrType::RefArray(self.ty(t)),
            TypeKind::TapArray(t) => ir::IrType::TapArray(self.ty(t)),
            TypeKind::Inbox(t) => ir::IrType::Inbox(self.ty(t)),
            TypeKind::Mailbox(t) => ir::IrType::Mailbox(self.ty(t)),
            TypeKind::Reply(t) => ir::IrType::Reply(self.ty(t)),
            TypeKind::View(t) => ir::IrType::View(self.ty(t)),
            TypeKind::Publisher(t) => ir::IrType::Publisher(self.ty(t)),
            TypeKind::Task(_) => ir::IrType::Task,
            TypeKind::Opaque { ref name } if name == "Listener" => ir::IrType::Listener,
            TypeKind::Opaque { .. } => ir::IrType::File,
            // A type parameter is opaque only *inside* a generic module [4.4]; by
            // lowering every instance has been substituted, so one reaching here is a
            // gap in the instance table rather than a program error.
            TypeKind::Parameter { ref name, .. } => {
                self.gave_up_without_a_span(&format!(
                    "the type parameter `{name}` reached lowering, so the instance table                      has a gap in it [4.4]"
                ));
                ir::IrType::Int
            }
            TypeKind::Error => {
                self.gave_up_without_a_span(
                    "a type the checker could not work out reached lowering",
                );
                ir::IrType::Int
            }
        };
        let ir_id = self.ir_types.intern(translated);
        self.translated.insert(id, ir_id);
        ir_id
    }

    /// The type an expression has, as an IR type.
    ///
    /// `wanted` is the place it is going into, which decides the two cases a checked
    /// type cannot: `nil` takes its type from the target [3.3], and an untyped numeric
    /// result takes the target's precision, since an intermediate has a scale and no
    /// precision [7.4].
    fn expr_ty(&mut self, e: &Expr, wanted: Option<ir::TypeId>) -> Option<ir::TypeId> {
        match self.facts.of(e) {
            Typed::Known(id) => Some(self.ty(id)),
            Typed::Nil => wanted,
            Typed::Number(v) => match (v.num, wanted) {
                (Num::Int, _) => Some(self.ir_types.intern(ir::IrType::Int)),
                // The destination's type, but only when it is one a `fixed` can live in:
                // it is where the precision comes from, and [7.4] gives an intermediate
                // none of its own. An `int` destination is not one -- "a `fixed` is
                // assigned to an `int` under the assignment rule" [7.4], which converts at
                // the assignment, so the expression is still a `fixed` here. Taking the
                // `int` made `f + 0` with an `int` destination emit *integer* arithmetic
                // over two decimal objects, which `clang` caught as
                // `llvm.sadd.with.overflow.ptr`.
                (Num::Fixed { .. }, Some(w)) if self.ir_types.is_decimal(w) => Some(w),
                (Num::Fixed { scale }, _) => {
                    // No target to borrow a precision from. [7.4] gives intermediates no
                    // bound, so the widest the options allow is the only honest answer.
                    Some(self.ir_types.intern(ir::IrType::Fixed {
                        precision: scale.max(1),
                        scale,
                    }))
                }
            },
            Typed::Unknown => None,
        }
    }

    // -- Snippets ----------------------------------------------------------

    /// The source text of a span, in the form `ir.md` §6.2 requires: comments removed,
    /// every run of whitespace collapsed to one space, trimmed.
    ///
    /// The report format is line-oriented, so a statement spread over four lines has to
    /// print as one.
    fn snippet(&self, at: Span) -> String {
        let Some(file) = self.sources.get(at.source) else {
            return String::new();
        };
        let text = at.text(&file.text);
        let mut out = String::new();
        let mut space = false;
        let mut in_comment = false;
        for c in text.chars() {
            if in_comment {
                if c == '\n' {
                    in_comment = false;
                    space = true;
                }
                continue;
            }
            // `#` starts a comment that runs to the end of the line [2]. A `#` inside a
            // string literal is not one, but a snippet is never taken across a literal's
            // own text in a way that could contain one: a span is an expression, and a
            // literal inside it is a single token.
            if c == '#' {
                in_comment = true;
                continue;
            }
            if c.is_whitespace() {
                space = true;
                continue;
            }
            if space && !out.is_empty() {
                out.push(' ');
            }
            space = false;
            out.push(c);
        }
        out
    }
}

// ---------------------------------------------------------------------------
// One procedure
// ---------------------------------------------------------------------------

/// The frame being built, and the block being filled.
struct Body<'a, 'b, 'd> {
    low: &'a mut Lowering<'b, 'd>,
    /// The name the module is emitted under, which an instance's is not its file's
    /// [4.4]. Every name that reaches the IR, and every lookup in a table keyed by the
    /// emitted program -- the signature table -- takes this one.
    module: String,
    /// The module the source is in. Every lookup against the *source* -- a written type,
    /// a declared exception, an instance alias -- takes this one, because a generic
    /// module is checked once and its names are its own.
    source: String,
    name: String,
    slots: Vec<ir::Slot>,
    params: u32,
    result: Option<ir::TypeId>,
    /// Name to slot, for parameters and locals.
    named: BTreeMap<String, u32>,
    places: u32,
    /// The type of each place register, which `type_of_place` needs in order to tell an
    /// alias from a conversion.
    place_types: BTreeMap<u32, ir::TypeId>,
    blocks: Vec<ir::Block>,
    /// The block instructions are being appended to.
    current: Vec<ir::Instr>,
    label: ir::Label,
    next_label: u32,
    sites: Vec<String>,
    /// Snippet text to site index, so one expression written twice costs one entry and
    /// the table stays a function of the program (ADR-008).
    site_index: BTreeMap<String, u32>,
    /// `(exit target, next target)` of each enclosing `while`, for `exit` and `next` [5].
    loops: Vec<(ir::Label, ir::Label)>,
    regions: Vec<ir::Region>,
    /// One record per `defer` statement, which is what bounds the frame [5.1].
    defers: u32,
    /// Whether the statement being lowered is inside a handler, for a bare `raise` [5.1].
    in_handler: usize,
    /// Whether the statement being lowered said `rounded` [7.4].
    ///
    /// A property of the statement that every rounding step inside it reads: "without
    /// `rounded`, losing a non-zero digit at any of them raises `LostPrecision`. With
    /// `rounded`, each rounds half away from zero."
    rounded: bool,
    /// The destination's scale, when the right-hand side is the **single** rounding step
    /// of a `rounded` assignment [7.4] and must therefore round once, "to the smaller of
    /// its own scale and the destination's scale, so the assignment loses nothing more".
    single_scale: Option<u32>,
    /// Owning temporaries created while lowering the statement in progress (A-011).
    ///
    /// A stack, because one expression nests inside another; `temps_mark` records where
    /// a scope started and `release_temps` unwinds to it.
    owning_temps: Vec<ir::Place>,
}

impl Lowering<'_, '_> {
    fn procedure(&mut self, source: &str, module: &str, decl: &Decl) -> Option<ir::Procedure> {
        let DeclKind::Proc {
            name, params, body, ..
        } = &decl.kind
        else {
            return None;
        };

        let mut slots = Vec::new();
        let mut named = BTreeMap::new();
        for p in params {
            let ParamType::Value(t) = &p.ty else {
                // A procedure parameter is second-class [7.2]: a code address, which this
                // slot holds so that the `callp` consuming it has a place to name. It owns
                // nothing and borrows nothing -- there is no object -- so the frame's
                // release walk passes over it (abi §4, kind 0).
                let ty = self.procedure_type(source, &p.ty)?;
                named.insert(p.name.text.clone(), slots.len() as u32);
                slots.push(ir::Slot {
                    ty,
                    owns: false,
                    borrows: false,
                    parameter: true,
                });
                continue;
            };
            // The *source* module: a parameter's type is written in the generic module's
            // own names, and `T` is a name only there [4.4].
            let Some(id) = self.written(source, t) else {
                self.gave_up(
                    p.name.span,
                    "the type of this parameter is not in the type graph",
                );
                return None;
            };
            let ty = self.ty(id);
            named.insert(p.name.text.clone(), slots.len() as u32);
            slots.push(ir::Slot {
                ty,
                // A parameter borrows: the caller releases it [7.2]. The flag is set
                // only where there is an owning reference to borrow.
                owns: false,
                borrows: self.ir_types.owns_storage(ty),
                parameter: true,
            });
        }
        let params = slots.len() as u32;
        for v in &body.vars {
            let Some(id) = self.written(source, &v.ty) else {
                self.gave_up(
                    v.name.span,
                    "the type of this variable is not in the type graph",
                );
                return None;
            };
            let ty = self.ty(id);
            named.insert(v.name.text.clone(), slots.len() as u32);
            slots.push(ir::Slot {
                ty,
                owns: self.ir_types.owns_storage(ty),
                borrows: false,
                parameter: false,
            });
        }

        let result = self
            .facts
            .sigs
            .get(module, &name.text)
            .and_then(|s| s.result)
            .map(|id| self.ty(id));

        let mut b = Body {
            low: self,
            module: module.to_owned(),
            source: source.to_owned(),
            name: name.text.clone(),
            slots,
            params,
            result,
            named,
            places: 0,
            place_types: BTreeMap::new(),
            blocks: Vec::new(),
            current: Vec::new(),
            label: ir::Label(0),
            next_label: 1,
            sites: Vec::new(),
            site_index: BTreeMap::new(),
            loops: Vec::new(),
            regions: Vec::new(),
            defers: 0,
            in_handler: 0,
            rounded: false,
            single_scale: None,
            owning_temps: Vec::new(),
        };
        // "entering a user-defined procedure | 1" [8.4].
        b.charge(steps::Event::ProcedureEntry);
        for s in &body.body {
            b.stmt(s);
        }
        b.finish();
        if b.low.failed {
            return None;
        }
        let Body {
            module,
            name,
            slots,
            params,
            result,
            places,
            blocks,
            sites,
            regions,
            defers,
            ..
        } = b;
        Some(ir::Procedure {
            module,
            name,
            slots,
            params,
            result,
            places,
            blocks,
            regions,
            defers,
            sites,
        })
    }
}

impl Lowering<'_, '_> {
    /// Lower one `share` declaration [4.2].
    ///
    /// The initializer becomes a procedure with no parameters whose result is the value,
    /// because that is what it is: "each initializer runs in a pseudo-task of its own,
    /// numbered 0, with a private heap. Its result is then copied into the shared region
    /// the way a message is copied." The copying and the marking are `almrt`'s; what
    /// lowering owes is a body that computes the value and returns it.
    ///
    /// It is a procedure and not a block of the program's entry because [7.5] needs a
    /// name for the report — "(initialization of Module::Name)" — and because the step
    /// budget, the memory limit and the shared-region limit all apply to it separately.
    fn share(
        &mut self,
        source: &str,
        module: &str,
        name: &crate::ast::Ident,
        ty: &crate::ast::Type,
        value: &Expr,
    ) -> Option<ir::Share> {
        let Some(id) = self.written(source, ty) else {
            self.gave_up(
                name.span,
                "the type of this `share` is not in the type graph",
            );
            return None;
        };
        let ty = self.ty(id);
        let mut b = Body {
            low: self,
            module: module.to_owned(),
            source: source.to_owned(),
            // Not a procedure name a call could reach: [4.2] makes a share a value, not
            // a procedure, and the report prints this form rather than a qualified name.
            name: format!("(initialization of {module}::{})", name.text),
            slots: Vec::new(),
            params: 0,
            result: Some(ty),
            named: BTreeMap::new(),
            places: 0,
            place_types: BTreeMap::new(),
            blocks: Vec::new(),
            current: Vec::new(),
            label: ir::Label(0),
            next_label: 1,
            sites: Vec::new(),
            site_index: BTreeMap::new(),
            loops: Vec::new(),
            regions: Vec::new(),
            defers: 0,
            in_handler: 0,
            rounded: false,
            single_scale: None,
            owning_temps: Vec::new(),
        };
        // An initializer is entered like any procedure, and [8.4] charges that: it runs
        // under the step budget, so the entry it is charged for has to be the same one.
        b.charge(steps::Event::ProcedureEntry);
        let returned = Stmt {
            kind: StmtKind::Return(Some(value.clone())),
            span: value.span,
        };
        b.stmt(&returned);
        b.finish();
        if b.low.failed {
            return None;
        }
        let Body {
            module: m,
            name: n,
            slots,
            places,
            blocks,
            sites,
            regions,
            defers,
            ..
        } = b;
        Some(ir::Share {
            name: name.text.clone(),
            ty,
            init: ir::Procedure {
                module: m,
                name: n,
                slots,
                params: 0,
                result: Some(ty),
                places,
                blocks,
                regions,
                defers,
                sites,
            },
        })
    }
}

impl Body<'_, '_, '_> {
    // -- Blocks ----------------------------------------------------------

    fn push(&mut self, i: ir::Instr) {
        self.current.push(i);
    }

    fn fresh_label(&mut self) -> ir::Label {
        let l = ir::Label(self.next_label);
        self.next_label += 1;
        l
    }

    /// End the block being filled with `terminator`, and start filling `next`.
    fn end_block(&mut self, terminator: ir::Instr, next: ir::Label) {
        let mut instrs = std::mem::take(&mut self.current);
        instrs.push(terminator);
        self.blocks.push(ir::Block {
            label: self.label,
            instrs,
        });
        self.label = next;
    }

    /// Close the last block, and the frame.
    ///
    /// Falling off the end of a procedure with a result is a program error the checker
    /// reports; here it only has to produce a block that ends in a terminator, which
    /// `ir.md` §8.5 requires of every block.
    fn finish(&mut self) {
        let instrs = std::mem::take(&mut self.current);
        let mut instrs = instrs;
        instrs.push(ir::Instr::Ret { value: None });
        self.blocks.push(ir::Block {
            label: self.label,
            instrs,
        });
    }

    /// A site index for this span's snippet, interning by text.
    fn site(&mut self, at: Span) -> ir::Site {
        let text = self.low.snippet(at);
        if let Some(i) = self.site_index.get(&text) {
            return ir::Site(*i);
        }
        let i = self.sites.len() as u32;
        self.sites.push(text.clone());
        self.site_index.insert(text, i);
        ir::Site(i)
    }

    /// A fresh frame slot for a temporary.
    ///
    /// A temporary is an ordinary slot because [7.2] makes a non-variable argument "a
    /// separate variable" that the callee aliases, so it must be addressable.
    /// A temporary that **borrows**: never released by this frame.
    ///
    /// The distinction the slot map exists to record [7.6]. A converted argument holds
    /// the caller's object without owning it, exactly as the parameter it is handed to
    /// does, so marking it `owns` would free the caller's object at frame exit.
    fn borrowing_temp(&mut self, ty: ir::TypeId) -> ir::Place {
        let i = self.slots.len() as u32;
        self.slots.push(ir::Slot {
            ty,
            owns: false,
            borrows: self.low.ir_types.owns_storage(ty),
            parameter: false,
        });
        ir::Place::Slot(i)
    }

    fn temp(&mut self, ty: ir::TypeId) -> ir::Place {
        let owns = self.low.ir_types.owns_storage(ty);
        let i = self.slots.len() as u32;
        self.slots.push(ir::Slot {
            ty,
            owns,
            borrows: false,
            parameter: false,
        });
        let place = ir::Place::Slot(i);
        if owns {
            // A-011: an owning temporary is released at the end of the statement that
            // created it, not at frame exit.
            self.owning_temps.push(place);
        }
        place
    }

    /// Where the current statement's owning temporaries begin.
    fn temps_mark(&self) -> usize {
        self.owning_temps.len()
    }

    /// Release the owning temporaries created since `mark`, innermost first (A-011).
    ///
    /// [7.6] lists the release points — an owner overwritten, an owning local going out
    /// of scope, a frame unwound, an owning object released — and a temporary is none of
    /// them, because the reference never says a call's result is held anywhere. The
    /// choice is not free: leaving them to frame exit makes a task's live size depend on
    /// how many distinct *call sites* a procedure has, and [8.5.1] makes live size
    /// observable through `OutOfMemory`. Releasing at the end of the statement keeps it a
    /// property of the program text, which is what [12] settled when it said release
    /// happens "at points the program text names".
    ///
    /// Almost always a no-op at run time: a temporary whose value was moved into a
    /// variable holds `nil` by then, and releasing `nil` frees nothing.
    fn release_temps(&mut self, mark: usize, at: Span) {
        while self.owning_temps.len() > mark {
            let place = self.owning_temps.pop().expect("a temporary above the mark");
            let site = self.site(at);
            self.charge_dyn(steps::Event::Release, place);
            self.push(ir::Instr::Release { place, site });
        }
    }

    fn fresh_place(&mut self) -> u32 {
        let p = self.places;
        self.places += 1;
        p
    }

    // -- Statements --------------------------------------------------------

    fn stmt(&mut self, s: &Stmt) {
        // A-011: the leaf statements open a scope for their owning temporaries. `if`,
        // `while` and `try` do not, because their nested statements each open their own
        // and their conditions are released where they are consumed; `return` does not,
        // because its result slot must outlive the release (see `return_stmt`); and
        // `defer` does not, because [5.1] says "objects the recorded call refers to stay
        // reachable until it has run", and it runs at frame exit. A-011 releases a
        // temporary at the end of the statement that created it, and for a `defer` that
        // is the statement that records the call rather than the one that makes it — so
        // `defer log(make());` released the record before `log` ever saw it. The
        // temporaries stay slots of the frame, and `ret` releases them after it has run
        // the deferred calls, which is the order [5.1] asks for.
        let scoped = !matches!(
            s.kind,
            StmtKind::If { .. }
                | StmtKind::While { .. }
                | StmtKind::Try { .. }
                | StmtKind::Return(_)
                | StmtKind::Defer { .. }
        );
        let mark = self.temps_mark();
        self.stmt_inner(s);
        if scoped {
            self.release_temps(mark, s.span);
        }
    }

    fn stmt_inner(&mut self, s: &Stmt) {
        match &s.kind {
            StmtKind::Assign {
                target,
                value,
                rounded,
            } => self.assign(s, target, value, *rounded),
            StmtKind::Call { call, .. } => {
                self.charge(steps::Event::Statement);
                self.call(call, None);
            }
            StmtKind::If { arms, otherwise } => self.if_stmt(arms, otherwise.as_deref()),
            StmtKind::While { condition, body } => self.while_stmt(condition, body),
            StmtKind::Return(value) => self.return_stmt(s, value.as_ref()),
            StmtKind::Exit | StmtKind::Next => {
                let Some((exit, next)) = self.loops.last().copied() else {
                    // The checker reports this; lowering only has to not emit a branch
                    // to a label that does not exist.
                    self.low.failed = true;
                    return;
                };
                let to = if matches!(s.kind, StmtKind::Exit) {
                    exit
                } else {
                    next
                };
                let after = self.fresh_label();
                self.end_block(ir::Instr::Br { to }, after);
            }
            StmtKind::Defer { call, .. } => self.defer_stmt(s, call),
            StmtKind::Raise(name) => self.raise_stmt(s, name.as_ref()),
            StmtKind::Try { body, handlers } => self.try_stmt(s, body, handlers),
        }
    }

    fn assign(&mut self, _s: &Stmt, target: &Designator, value: &Expr, rounded: bool) {
        self.charge(steps::Event::Statement);
        // [6]: strict left to right, "incl. target index expressions before the
        // right-hand side". The target's own index expressions are therefore evaluated
        // first, which is what naming the place before the value does.
        let Some(place) = self.place_of(target) else {
            self.low.failed = true;
            return;
        };
        let want = self.low.expr_ty(
            &Expr {
                kind: ExprKind::Designator(target.clone()),
                span: target.span,
            },
            None,
        );
        let computed = self.computed_as(want);
        // [7.4]: `rounded` belongs to the statement, and every rounding step inside the
        // right-hand side reads it. Single rounding needs the destination's scale as
        // well, so that the one step rounds to "the smaller of its own scale and the
        // destination's scale".
        self.rounded = rounded;
        self.single_scale = if rounded && self.is_single_step(value) {
            want.and_then(|w| self.scale_of(w))
        } else {
            None
        };
        // "An `int` acts as a `fixed` of scale 0 when mixed with fixed values" [7.4], and
        // an assignment is where the two mix: `a := 5` with `a` a `fixed` is the plainest
        // case there is. A decimal in the heap is a decimal (abi §11.1), so the `int` has
        // to become one -- the same conversion an argument gets, and for the same reason.
        // Without it the literal was stored as a bare word where a reference belongs,
        // which `clang` caught as `store ptr 5` and a program could not have survived.
        let from = if self.wants_fixed(want) && self.is_int_expr(value) {
            self.fixed_arg(value)
        } else {
            self.value(value, computed)
        };
        let single = self.single_scale.is_some();
        self.single_scale = None;
        let Some(from) = from else {
            self.rounded = false;
            self.low.failed = true;
            return;
        };
        // Under single rounding the step has already rounded to the destination's scale,
        // so the assignment "loses nothing more" and emits no rescale of its own. That is
        // not an optimization: a second rescale here would be a second rounding, which is
        // exactly what the rule exists to prevent.
        // `self.rounded` is still set here on purpose: the assignment's own rescale is
        // one of [7.4]'s rounding steps, and "with `rounded`, each rounds half away from
        // zero". Cleared only once the statement is over.
        self.store_scaled(place, from, want, value.span, !single);
        self.rounded = false;
    }

    /// Is the whole right-hand side a single rounding step [7.4]?
    ///
    /// Read from the checker's record rather than recomputed: deciding it needs to know
    /// whether `divide` names the library's or the module's own [4.1], which is a scope
    /// question lowering cannot answer and the checker already has.
    fn is_single_step(&self, e: &Expr) -> bool {
        self.low.facts.single_rounding.contains(&e.span)
    }

    /// Write a value into a place, choosing between a copy, a move and taking a tap.
    ///
    /// [3.5]: "Assignment of `int`, `byte`, `bool`, `char`, `fixed`, records and fixed
    /// arrays copies the value. Assignment of an owning `ref` **moves** the object and
    /// leaves the source `nil`. Assignment of a `tap` copies the tap."
    fn store(&mut self, place: ir::Place, from: ir::Place, want: Option<ir::TypeId>, at: Span) {
        self.store_scaled(place, from, want, at, true);
    }

    /// `store`, with the choice of whether the assignment's own rescale is due.
    ///
    /// It is not, and only, when the right-hand side was the single rounding step of a
    /// `rounded` assignment and has already rounded to this place's scale [7.4].
    fn store_scaled(
        &mut self,
        place: ir::Place,
        from: ir::Place,
        want: Option<ir::TypeId>,
        at: Span,
        rescale: bool,
    ) {
        let Some(ty) = want else {
            self.low.failed = true;
            return;
        };
        // "**Assignment is where precision is checked.** Too many integer digits raises
        // `Overflow`. If non-zero fractional digits would be lost, `LostPrecision` is
        // raised, unless the statement says `rounded`" [7.4]. Emitted only where the
        // scales differ: at an equal scale there is nothing to round and no digit to
        // lose, so a rescale would be a charge and a check for no event.
        // "a `fixed` is assigned to an `int` under the assignment rule above" [7.4]: the
        // destination holds a word and the source is a decimal in the heap (abi §11.1), so
        // the write is a conversion and not a store. Worked out before the rescale,
        // because it decides what the rescale's destination type is: a rescale of a
        // `fixed` answers a `fixed`, whatever the assignment ends in.
        let to_int = matches!(
            self.low.ir_types.get(self.low.ir_types.underlying(ty)),
            ir::IrType::Int
        ) && self.type_of_place(from).is_some_and(|had| {
            matches!(
                self.low.ir_types.get(self.low.ir_types.underlying(had)),
                ir::IrType::Fixed { .. }
            )
        });
        let from = if rescale
            && let (Some(into), Some(have)) = (self.scale_of(ty), self.place_scale(from))
            && into != have
        {
            let site = self.site(at);
            // At scale 0 into an `int`: a `fixed(p, 0)` of the source's own precision, not
            // the destination's type. `self.temp(ty)` with `ty` an `int` gave the rescale a
            // word to write a decimal into, which is a type error the IR cannot state and
            // `clang` reported as a pointer where an `i64` belonged.
            let holds = if to_int {
                let had = self.type_of_place(from).unwrap_or(ty);
                self.rescaled(had, Some(into))
            } else {
                ty
            };
            let tmp = self.temp(holds);
            self.push(ir::Instr::Rescale {
                dst: tmp,
                src: from,
                scale: into,
                mode: None,
                rounded: self.rounded,
                site,
            });
            tmp
        } else {
            from
        };
        if to_int {
            // "Too many integer digits raises `Overflow`" [7.4], which the instruction
            // checks: an `int` is a checked 64-bit integer [7.3], so a value that does not
            // fit in one has too many digits for it. The fractional digits are already
            // gone -- the rescale above is the rounding step that loses them.
            let site = self.site(at);
            self.push(ir::Instr::ToInt {
                dst: place,
                src: from,
                site,
            });
            return;
        }
        let site = self.site(at);
        let owns = self.low.ir_types.owns_storage(ty);
        if owns {
            // A-013: a source that lies *inside* an object is emptied before the target is
            // released, because the target's release may reach it. `s.top := s.top.link`
            // is the case, and it is the commonest way to walk a chain there is: releasing
            // `s.top` first frees the cell the source is a field of, and the rest of the
            // list with it, and the move then reads freed storage.
            //
            // Which sources can lie inside the object: a computed place is the end of a
            // `field`/`elem` chain, so it can. A frame slot cannot -- no heap object owns
            // a frame -- which is why `s.top := c` needs none of this and keeps the shape
            // the snapshots have.
            let from = if matches!(from, ir::Place::Computed(_)) {
                let held = self.temp(ty);
                self.push(ir::Instr::Move {
                    dst: held,
                    src: from,
                });
                held
            } else {
                from
            };
            // "If the target is not `nil`, the object it held is released first, before
            // the move" [7.6]. Unconditionally emitted: whether it is `nil` is a run-time
            // question, and `release` on `nil` is a no-op.
            self.charge_dyn(steps::Event::Release, place);
            self.push(ir::Instr::Release { place, site });
            self.push(ir::Instr::Move {
                dst: place,
                src: from,
            });
            return;
        }
        if self.low.ir_types.is_tap(ty) {
            self.push(ir::Instr::Taken {
                dst: place,
                src: from,
            });
            return;
        }
        // [7.3]: raise rather than wrap, and before the narrowing copy, not after.
        self.byte_check(from, ty, site);
        self.push(ir::Instr::Copy {
            dst: place,
            src: from,
        });
    }

    fn return_stmt(&mut self, _s: &Stmt, value: Option<&Expr>) {
        self.charge(steps::Event::Statement);
        let value = match value {
            None => None,
            Some(e) => {
                let want = self.result;
                // The result is read into a slot of its own *before* the frame's owners
                // are released, because a release can empty the very place the result
                // was read from. It is allocated **before** the temporary scope opens,
                // so that the A-011 release at the end of the statement does not reach
                // the very value being returned.
                let Some(ty) = want else {
                    self.low.failed = true;
                    return;
                };
                let out = self.temp(ty);
                let mark = self.temps_mark();
                let computed = self.computed_as(want);
                let Some(p) = self.value(e, computed) else {
                    self.low.failed = true;
                    return;
                };
                self.store(out, p, want, e.span);
                self.release_temps(mark, e.span);
                self.exit_status_range(out, ty, e.span);
                Some(out)
            }
        };
        // **No release of the frame's owners here.** `ret` does it, from the slot map
        // (`ir.md` §4), and it has to, because of the order [5.1] fixes: "A `return e`
        // computes its result first. The deferred calls then run, and then control goes
        // back to the caller", and "objects the recorded call refers to stay reachable
        // until it has run". Releasing the owners before `ret` would hand a deferred
        // call a `nil` it was recorded with a live object for.
        let after = self.fresh_label();
        self.end_block(ir::Instr::Ret { value }, after);
    }

    /// `start(): int` returns the program's exit status, which [9.1] requires to be 0
    /// to 255, "otherwise the `return` raises `Overflow`".
    ///
    /// Emitted here and not in `almbe`'s `alm_start` wrapper (abi §10) because [9.1]
    /// says *the `return`* raises: the report has to name that expression [7.5], and a
    /// check after the call would both name the wrong one and have no frame of its own
    /// to be reported from.
    ///
    /// Two comparisons and two branches, with no charge: [8.4] prices the condition of
    /// an `if` or a `while`, and this is neither — it is a check on an operation, like
    /// the overflow test on `+`, which the step table does not price separately.
    fn exit_status_range(&mut self, out: ir::Place, ty: ir::TypeId, at: Span) {
        if self.name != "start" || self.module != self.low.main {
            return;
        }
        if self.low.ir_types.get(self.low.ir_types.underlying(ty)) != &ir::IrType::Int {
            return;
        }
        let site = self.site(at);
        let bool_ = self.low.ir_types.intern(ir::IrType::Bool);
        let zero = self.low.constants.intern(ir::Constant::Int(0));
        let max = self.low.constants.intern(ir::Constant::Int(255));

        let low_ok = self.fresh_label();
        let bad = self.fresh_label();
        let ok = self.fresh_label();

        let floor = self.temp(ty);
        let in_range = self.temp(bool_);
        self.push(ir::Instr::Load {
            dst: floor,
            constant: zero,
        });
        self.push(ir::Instr::Compare {
            op: ir::CmpOp::Le,
            dst: in_range,
            left: floor,
            right: out,
        });
        self.end_block(
            ir::Instr::BrIf {
                cond: in_range,
                then_to: low_ok,
                else_to: bad,
            },
            low_ok,
        );

        let ceiling = self.temp(ty);
        let under = self.temp(bool_);
        self.push(ir::Instr::Load {
            dst: ceiling,
            constant: max,
        });
        self.push(ir::Instr::Compare {
            op: ir::CmpOp::Le,
            dst: under,
            left: out,
            right: ceiling,
        });
        self.end_block(
            ir::Instr::BrIf {
                cond: under,
                then_to: ok,
                else_to: bad,
            },
            bad,
        );

        // `raise` ends its block: control cannot continue past it, it goes to a handler
        // or out of the frame (ir §3.6), so there is no branch to the normal path here.
        self.end_block(
            ir::Instr::Raise {
                module: String::new(),
                name: alm_core::Predefined::Overflow.name().to_owned(),
                site,
            },
            ok,
        );
    }

    fn if_stmt(&mut self, arms: &[(Expr, Vec<Stmt>)], otherwise: Option<&[Stmt]>) {
        let done = self.fresh_label();
        for (cond, body) in arms {
            // "evaluating the condition of `if`, `elsif` or `while` | 1 each time" [8.4].
            self.charge(steps::Event::Condition);
            let Some(c) = self.condition(cond) else {
                self.low.failed = true;
                return;
            };
            let then = self.fresh_label();
            let next = self.fresh_label();
            self.end_block(
                ir::Instr::BrIf {
                    cond: c,
                    then_to: then,
                    else_to: next,
                },
                then,
            );
            for s in body {
                self.stmt(s);
            }
            self.end_block(ir::Instr::Br { to: done }, next);
        }
        if let Some(body) = otherwise {
            for s in body {
                self.stmt(s);
            }
        }
        self.end_block(ir::Instr::Br { to: done }, done);
    }

    fn while_stmt(&mut self, condition: &Expr, body: &[Stmt]) {
        let head = self.fresh_label();
        let done = self.fresh_label();
        self.end_block(ir::Instr::Br { to: head }, head);
        self.charge(steps::Event::Condition);
        let Some(c) = self.condition(condition) else {
            self.low.failed = true;
            return;
        };
        let inside = self.fresh_label();
        self.end_block(
            ir::Instr::BrIf {
                cond: c,
                then_to: inside,
                else_to: done,
            },
            inside,
        );
        self.loops.push((done, head));
        for s in body {
            self.stmt(s);
        }
        self.loops.pop();
        self.end_block(ir::Instr::Br { to: head }, done);
    }

    fn condition(&mut self, e: &Expr) -> Option<ir::Place> {
        let b = self.low.ir_types.intern(ir::IrType::Bool);
        // A condition's owning temporaries are released here, where the condition has
        // been evaluated, and not at the end of the `if` or `while` — the body may
        // allocate, and a temporary held across it would inflate the live size [8.5.1]
        // for as long as the loop runs (A-011). The result is a `bool`, so the release
        // cannot reach it.
        let mark = self.temps_mark();
        let c = self.value(e, Some(b));
        self.release_temps(mark, e.span);
        c
    }
}

impl Body<'_, '_, '_> {
    /// Charge a constant-cost row of [8.4].
    ///
    /// The event is the row, not a number, so that a charge in the wrong place is a
    /// *typed* mistake rather than an indistinguishable `1`.
    fn charge(&mut self, event: steps::Event) {
        let steps = event
            .constant_steps()
            .expect("a constant row of the step table");
        self.push(ir::Instr::Charge { steps, event });
    }

    /// The scale a value of this type carries [7.4].
    ///
    /// `None` for anything that is not a number: there is no rescaling to do, and the
    /// caller must not invent a scale for it.
    fn scale_of(&self, ty: ir::TypeId) -> Option<u32> {
        match self.low.ir_types.get(self.low.ir_types.underlying(ty)) {
            ir::IrType::Fixed { scale, .. } => Some(*scale),
            // "An `int` acts as a `fixed` of scale 0 when mixed with fixed values", and
            // "the same rule applies when a `fixed` is assigned to an `int`" [7.4].
            ir::IrType::Int => Some(0),
            _ => None,
        }
    }

    /// `ty` with its scale replaced, keeping its precision.
    ///
    /// The type a temporary needs when it holds an intermediate: [7.4] gives
    /// intermediates no declared precision, so the precision the checker computed for
    /// the expression is the one to keep, while the scale is the arithmetic's.
    fn rescaled(&mut self, ty: ir::TypeId, scale: Option<u32>) -> ir::TypeId {
        let Some(scale) = scale else { return ty };
        match self.low.ir_types.get(self.low.ir_types.underlying(ty)) {
            ir::IrType::Fixed { precision, .. } => {
                let precision = (*precision).max(scale);
                self.low
                    .ir_types
                    .intern(ir::IrType::Fixed { precision, scale })
            }
            _ => ty,
        }
    }

    /// The scale of whatever a place holds, when lowering knows its type.
    fn place_scale(&self, place: ir::Place) -> Option<u32> {
        self.scale_of(self.type_of_place(place)?)
    }

    /// Charge a copy price the program text fixes.
    ///
    /// Only for a row [8.4] prices by a graph, where lowering can see the whole graph:
    /// `new(R)` and a string literal. Folding is safe because `copy_price` over a
    /// statically known graph is a function of the IR, so the two compilers fold the same
    /// sites and the artifacts stay byte-identical — and it is not coalescing (ADR-005),
    /// which is about merging two *events* into one charge.
    fn charge_fixed(&mut self, event: steps::Event, steps: u64) {
        debug_assert!(
            matches!(event.pricing(), steps::Pricing::EitherWay),
            "{} is not priced by a graph",
            event.describe()
        );
        self.push(ir::Instr::Charge { steps, event });
    }

    /// Charge a row [8.4] prices at run time, over the one operand it names.
    fn charge_dyn(&mut self, event: steps::Event, operand: ir::Place) {
        debug_assert!(
            !alm_core::ir::binary::priced_over_two(event),
            "{} is priced over two operands",
            event.describe()
        );
        self.charge_over(event, operand, None);
    }

    /// Charge a `fixed` operation, over **both** its operands.
    ///
    /// [8.4] prices an add or subtract by "the limb count of the larger operand" and a
    /// multiply or divide by "the product of the operands' limb counts", so one operand
    /// is not enough to compute either. It carried only the left one until a reviewer
    /// noticed, and the right one was recoverable only by reading the instruction on the
    /// next line.
    fn charge_fixed_op(&mut self, event: steps::Event, left: ir::Place, right: ir::Place) {
        debug_assert!(
            alm_core::ir::binary::priced_over_two(event),
            "{} is priced over one operand",
            event.describe()
        );
        self.charge_over(event, left, Some(right));
    }

    fn charge_over(&mut self, event: steps::Event, operand: ir::Place, right: Option<ir::Place>) {
        debug_assert!(
            event.constant_steps().is_none(),
            "{} has a constant cost",
            event.describe()
        );
        self.push(ir::Instr::ChargeDyn {
            event,
            operand,
            right,
        });
    }

    /// The type a value destined for `want` is actually computed in.
    ///
    /// [7.3]: `byte` "mixes with `int` in arithmetic and comparison as an `int` does with
    /// `fixed`: the operation is carried out on `int` values, and assigning the result to
    /// a `byte` raises `Overflow` outside 0 to 255". So the temporaries of a byte-valued
    /// expression are `int` temporaries, and the narrowing happens once, at the write,
    /// where `bytecheck` guards it. Computing in a `byte` temporary instead would put the
    /// out-of-range value in a byte-width location before anything could object, and the
    /// check would then be reading an already-wrapped number — the one outcome [7.3]
    /// rules out ("no wrapping").
    fn computed_as(&mut self, want: Option<ir::TypeId>) -> Option<ir::TypeId> {
        let want = want?;
        if self.low.ir_types.is_byte(want) {
            return Some(self.low.ir_types.intern(ir::IrType::Int));
        }
        Some(want)
    }

    /// Guard a write into a `byte` place.
    ///
    /// Skipped when the source is already a `byte` place, which cannot be out of range:
    /// an elision, but not an optimization the two compilers could disagree about, since
    /// it is decided by the declared types alone.
    fn byte_check(&mut self, from: ir::Place, ty: ir::TypeId, site: ir::Site) {
        if !self.low.ir_types.is_byte(ty) {
            return;
        }
        if self
            .type_of_place(from)
            .is_some_and(|t| self.low.ir_types.is_byte(t))
        {
            return;
        }
        self.push(ir::Instr::ByteCheck { place: from, site });
    }

    /// The step [8.4] charges for reaching a field or element through a `tap`.
    ///
    /// Through a `ref` it is free: a borrow or an owner cannot be stale, so there is no
    /// generation to compare [7.6]. The charge is a separate instruction rather than a
    /// cost on the dereference because ADR-005 never merges charges — folding this one
    /// into the statement's charge would move the yield point, and with it the round a
    /// following `send` lands in.
    fn charge_tap(&mut self, through: ir::Through) {
        if through == ir::Through::Tap {
            self.charge(steps::Event::TapReach);
        }
    }

    // -- Places ------------------------------------------------------------

    /// The place a designator names: a frame slot, or a place register reached by a
    /// chain of `field` and `elem`.
    ///
    /// Selectors are walked left to right, which is also the order [6] requires their
    /// index expressions to be evaluated in.
    fn place_of(&mut self, d: &Designator) -> Option<ir::Place> {
        // A local shadows nothing a qualified name can reach, and [4.1] lets a module's
        // own declaration hide an imported one, so the order here is the scope order:
        // slot, then this module's shares and constants, then the named module's.
        let module = d.base.module.as_ref().map(|m| m.text.as_str());
        if module.is_none()
            && let Some(slot) = self.named.get(&d.base.name.text).copied()
        {
            return self.walk_selectors(
                ir::Place::Slot(slot),
                self.slots[slot as usize].ty,
                &d.selectors,
                d.span,
            );
        }
        let owner = module.unwrap_or(&self.module).to_owned();
        if let Some(place) = self.shared(&owner, d) {
            return Some(place);
        }
        self.low.gave_up(
            d.span,
            &format!(
                "`{}` is not a slot, a share or a constant",
                d.base.name.text
            ),
        );
        None
    }

    /// Intern the constant `d` names, if it names one [4.1].
    ///
    /// A local hides it, and a selector on it is already rejected by the checker, so a
    /// bare name reaches a constant only when no slot has it.
    fn const_of(&mut self, d: &Designator) -> Option<ir::ConstId> {
        if !d.selectors.is_empty() {
            return None;
        }
        if d.base.module.is_none() && self.named.contains_key(&d.base.name.text) {
            return None;
        }
        let owner = match &d.base.module {
            Some(m) => m.text.clone(),
            None => self.module.clone(),
        };
        let value = self.low.consts.get(&owner, &d.base.name.text)?.clone();
        Some(self.low.constants.intern(match value {
            crate::consts::ConstValue::Int(v) => ir::Constant::Int(v),
            crate::consts::ConstValue::Bool(b) => ir::Constant::Bool(b),
            crate::consts::ConstValue::Char(c) => ir::Constant::Char(c),
            crate::consts::ConstValue::Fixed(d) => ir::Constant::Fixed {
                negative: d.is_negative(),
                digits: trim_zeros(&d.unscaled_digits()),
                scale: d.scale(),
            },
        }))
    }

    /// Read module `owner`'s `share` named by `d`, if it has one [4.2].
    fn shared(&mut self, owner: &str, d: &Designator) -> Option<ir::Place> {
        let index = self
            .low
            .shares
            .get(owner)?
            .iter()
            .position(|n| *n == d.base.name.text)? as u32;
        let ty = self.low.facts.sigs.share(owner, &d.base.name.text)??;
        let ty = self.low.ty(ty);
        let dst = self.fresh_place();
        self.push(ir::Instr::Shared {
            dst,
            module: owner.to_owned(),
            index,
        });
        self.place_types.insert(dst, ty);
        self.walk_selectors(ir::Place::Computed(dst), ty, &d.selectors, d.span)
    }

    /// Follow a chain of selectors from a place of known type.
    ///
    /// Shared between a designator and a call's result [6], because the reference draws
    /// no distinction between them: "the selectors apply to the result. A reference
    /// result is followed, so a `nil` result raises `NilReference` and an index out of
    /// range raises `IndexRange`. A record or fixed-length array result is read from the
    /// temporary that holds it." Both of those are what `field` and `elem` already do —
    /// `referent` is the step that reads through a reference and leaves a record or
    /// array alone — so the only thing a call's result needed was a place to start from.
    fn walk_selectors(
        &mut self,
        from: ir::Place,
        from_ty: ir::TypeId,
        selectors: &[Selector],
        span: Span,
    ) -> Option<ir::Place> {
        let mut place = from;
        let mut ty = from_ty;
        for selector in selectors {
            let through = if self.low.ir_types.is_tap(ty) {
                ir::Through::Tap
            } else {
                ir::Through::Ref
            };
            let site = self.site(span);
            let reached = self.referent(ty);
            match selector {
                Selector::Field(name) => {
                    let Some((index, field_ty)) = self.field_of(reached, &name.text) else {
                        // The checker rejects a field a record does not have, so reaching
                        // here means the type graph and the checker disagree — reported,
                        // because a silent `None` here reaches a caller that only sets
                        // `failed`, and the compiler then exits 0 having written nothing.
                        self.low.gave_up(
                            span,
                            &format!("no field `{}` on the type this reaches", name.text),
                        );
                        return None;
                    };
                    let dst = self.fresh_place();
                    self.charge_tap(through);
                    self.push(ir::Instr::Field {
                        dst,
                        base: place,
                        index,
                        through,
                        site,
                    });
                    place = ir::Place::Computed(dst);
                    ty = field_ty;
                    self.place_types.insert(dst, ty);
                }
                Selector::Index(e) => {
                    let int = self.low.ir_types.intern(ir::IrType::Int);
                    let index = self.value(e, Some(int))?;
                    let Some(element) = self.element_of(reached) else {
                        self.low
                            .gave_up(span, "an index on a type that is not an array");
                        return None;
                    };
                    let dst = self.fresh_place();
                    // After the index, because [6] evaluates it first, and immediately
                    // before the dereference, because that is the event being priced.
                    self.charge_tap(through);
                    self.push(ir::Instr::Elem {
                        dst,
                        base: place,
                        index,
                        through,
                        site,
                    });
                    place = ir::Place::Computed(dst);
                    ty = element;
                    self.place_types.insert(dst, ty);
                }
            }
        }
        Some(place)
    }

    /// The type of a place, when lowering knows it.
    ///
    /// A frame slot always; a place register only if it came from a selector whose base
    /// type was known, which is every one lowering emits.
    fn type_of_place(&self, place: ir::Place) -> Option<ir::TypeId> {
        match place {
            ir::Place::Slot(i) => self.slots.get(i as usize).map(|s| s.ty),
            ir::Place::Computed(i) => self.place_types.get(&i).copied(),
        }
    }

    /// The `ref` form of a `tap` type: `tap T` to `ref T`, `tap array of T` to
    /// `ref array of T`. `None` when it is not a tap at all.
    ///
    /// The two forms reach the same thing and differ only in whether the reference owns
    /// and what a dereference costs [7.6], [8.4], which is why one converts to the other
    /// at a call and nowhere else.
    fn reference_form(&mut self, ty: ir::TypeId) -> Option<ir::TypeId> {
        let made = match self.low.ir_types.get(self.low.ir_types.underlying(ty)) {
            ir::IrType::Tap(t) => ir::IrType::Ref(*t),
            ir::IrType::TapArray(t) => ir::IrType::RefArray(*t),
            _ => return None,
        };
        Some(self.low.ir_types.intern(made))
    }

    /// What a reference reaches, or the type itself when it is not one.
    fn referent(&self, ty: ir::TypeId) -> ir::TypeId {
        match self.low.ir_types.get(self.low.ir_types.underlying(ty)) {
            ir::IrType::Ref(t) | ir::IrType::Tap(t) => *t,
            _ => ty,
        }
    }

    fn field_of(&self, record: ir::TypeId, name: &str) -> Option<(u32, ir::TypeId)> {
        let ir::IrType::Record { fields, .. } =
            self.low.ir_types.get(self.low.ir_types.underlying(record))
        else {
            return None;
        };
        fields
            .iter()
            .position(|f| f.name == name)
            .map(|i| (i as u32, fields[i].ty))
    }

    /// The length of a `new(array of T, n)` where the text fixes it [4].
    ///
    /// A throwaway `Diagnostics` because this is an attempt to fold and not a demand:
    /// a length that is not constant is the ordinary case, not a mistake.
    fn constant_length(&mut self, length: &Expr) -> Option<u64> {
        let mut quiet = Diagnostics::new();
        let module = self.module.clone();
        crate::consts::evaluate_expr(&module, self.low.consts, length, &mut quiet)
            .filter(|_| !quiet.has_errors())
            .and_then(|v| v.as_int())
            .and_then(|n| u64::try_from(n).ok())
    }

    fn element_of(&self, array: ir::TypeId) -> Option<ir::TypeId> {
        match self.low.ir_types.get(self.low.ir_types.underlying(array)) {
            ir::IrType::Array { element, .. }
            | ir::IrType::RefArray(element)
            | ir::IrType::TapArray(element) => Some(*element),
            _ => None,
        }
    }

    // -- Expressions -------------------------------------------------------

    /// Evaluate an expression into a place.
    ///
    /// A designator yields the place *itself*, not a copy of it, which is what makes an
    /// argument a true alias [7.2]. Everything else lands in a fresh temporary.
    fn value(&mut self, e: &Expr, want: Option<ir::TypeId>) -> Option<ir::Place> {
        match &e.kind {
            ExprKind::Paren(inner) => self.value(inner, want),
            ExprKind::Designator(d) => {
                // A constant is a value, not a place: [4.1] makes it "a name for a value
                // fixed at compile time", so it has no storage to alias. It is checked
                // before the designator so that a qualified constant needs no place.
                if let Some(k) = self.const_of(d) {
                    let ty = self.low.expr_ty(e, want);
                    return self.constant(k, ty);
                }
                self.place_of(d)
            }
            ExprKind::Int { value } => {
                let k = self.low.constants.intern(ir::Constant::Int(*value));
                let ty = match want {
                    // "An `int` acts as a `fixed` of scale 0 when mixed with fixed
                    // values" [7.4] — so where a `fixed` is wanted the literal is still
                    // scale 0, and the assignment's rescale fills in the zeros. Typing it
                    // at the destination's scale instead would claim digits the literal
                    // does not have.
                    Some(t) => {
                        let scale = self.scale_of(t).map(|_| 0);
                        Some(self.rescaled(t, scale))
                    }
                    None => Some(self.low.ir_types.intern(ir::IrType::Int)),
                };
                self.constant(k, ty)
            }
            ExprKind::Bool(b) => {
                let k = self.low.constants.intern(ir::Constant::Bool(*b));
                let ty = self.low.ir_types.intern(ir::IrType::Bool);
                self.constant(k, Some(ty))
            }
            ExprKind::Char(c) => {
                let k = self.low.constants.intern(ir::Constant::Char(*c));
                let ty = self.low.ir_types.intern(ir::IrType::Char);
                self.constant(k, Some(ty))
            }
            ExprKind::Fixed { digits, scale } => {
                let k = self.low.constants.intern(ir::Constant::Fixed {
                    negative: false,
                    digits: trim_zeros(digits),
                    scale: *scale,
                });
                // The literal's **own** scale, not the destination's. `1v005` written
                // into a `fixed(7,2)` has three fractional digits and the assignment is
                // where the third is checked [7.4]: typed at the destination's scale the
                // digit would vanish with neither a `LostPrecision` nor a rounding.
                let ty = self
                    .low
                    .expr_ty(e, want)
                    .map(|t| self.rescaled(t, Some(*scale)));
                self.constant(k, ty)
            }
            ExprKind::Nil => {
                let ty = want?;
                let p = self.temp(ty);
                self.push(ir::Instr::Nil { dst: p });
                Some(p)
            }
            ExprKind::Str(text) => {
                // "a new, mutable `String` each time it is evaluated" [3.4], so this
                // allocates and is charged the copy price of what it creates [8.4].
                let k = self.low.constants.intern(ir::Constant::Text(text.clone()));
                let ty = self.low.expr_ty(e, want).or_else(|| self.string_type())?;
                let p = self.temp(ty);
                let site = self.site(e.span);
                // The literal's length is in the text, so the price is too: one object
                // of `1 + n` units [8.4], folded rather than recomputed per evaluation.
                let chars = text.chars().count() as u64;
                let ch = self.low.ir_types.intern(ir::IrType::Char);
                let units = self.low.ir_types.ref_array_object_units(ch, chars);
                self.charge_fixed(steps::Event::CopyPrice, steps::copy_price(1, units));
                self.push(ir::Instr::NewText {
                    dst: p,
                    constant: k,
                    site,
                });
                Some(p)
            }
            ExprKind::Not(inner) => {
                let b = self.low.ir_types.intern(ir::IrType::Bool);
                let src = self.value(inner, Some(b))?;
                let p = self.temp(b);
                self.push(ir::Instr::Not { dst: p, src });
                Some(p)
            }
            ExprKind::Negate(inner) => {
                let ty = self.low.expr_ty(e, want)?;
                let src = self.value(inner, Some(ty))?;
                let p = self.temp(ty);
                let site = self.site(e.span);
                if self.low.ir_types.is_decimal(ty) {
                    self.push(ir::Instr::DecNeg { dst: p, src });
                } else {
                    self.push(ir::Instr::IntNeg { dst: p, src, site });
                }
                Some(p)
            }
            ExprKind::New(_) => {
                let ty = self.low.expr_ty(e, want)?;
                let p = self.temp(ty);
                let site = self.site(e.span);
                let record = self.referent(ty);
                // "`new` | the copy price of the objects created" [8.4]. One zeroed
                // record of a size the type table fixes, so the whole price is a
                // constant — and `copy_price` of a statically known graph is a function
                // of the IR, so both compilers fold exactly the same sites.
                let units = self.low.ir_types.units(record);
                self.charge_fixed(steps::Event::CopyPrice, steps::copy_price(1, units));
                self.push(ir::Instr::New {
                    dst: p,
                    ty: record,
                    site,
                });
                Some(p)
            }
            ExprKind::NewArray { length, .. } => {
                let ty = self.low.expr_ty(e, want)?;
                let int = self.low.ir_types.intern(ir::IrType::Int);
                let n = self.value(length, Some(int))?;
                let element = self.element_of(self.referent(ty))?;
                let p = self.temp(ty);
                let site = self.site(e.span);
                // "`new` | the copy price of the objects created" [8.4]. The object is
                // `1 + n × T` units, or `1 + ⌈n / 8⌉` for bytes — so where `n` is fixed
                // by the program text the whole price is, and §3.8 prefers the constant:
                // `new(array of int, Size)` is as statically known as `new(R)`.
                match self.constant_length(length) {
                    Some(count) => {
                        let units = self.low.ir_types.ref_array_object_units(element, count);
                        self.charge_fixed(steps::Event::CopyPrice, steps::copy_price(1, units));
                    }
                    // Otherwise the length is the run's to decide. The operand is the
                    // length and not a graph, which §3.8 says of this one case: there is
                    // no graph yet, the object is the one being created, and its element
                    // type is named by the `newarray` the charge sits in front of.
                    None => self.charge_dyn(steps::Event::CopyPrice, n),
                }
                self.push(ir::Instr::NewArray {
                    dst: p,
                    element,
                    length: n,
                    site,
                });
                Some(p)
            }
            ExprKind::Call { call, selectors } if selectors.is_empty() => {
                // A numeric built-in first: [9] has the compiler check these, and the
                // result's *scale* is often not the destination's — `divide(a, b, 3)`
                // into a scale-2 variable rounds at the assignment — so the temporary it
                // goes into has to be typed here rather than from `want`.
                if let Some(result) = self.builtin(call, want) {
                    return result;
                }
                // `expr_ty` answers `None` for a callee with no signature — a library
                // name, or a built-in — and says nothing about it, so `?` alone refused
                // the program in silence. `result_type` makes the report, and is also
                // what the selector arm below already uses.
                let ty = match self.low.expr_ty(e, want) {
                    Some(ty) => ty,
                    None => self.result_type(call)?,
                };
                let out = self.temp(ty);
                self.call(call, Some(out))?;
                Some(out)
            }
            ExprKind::Call { call, selectors } => {
                // With selectors, `want` describes the *selected* value, so the result
                // temporary has to come from the callee's declared result type instead —
                // the one place lowering reads a signature for a type rather than for an
                // arity. A built-in has no signature either, and gives its own place.
                if let Some(result) = self.builtin(call, None) {
                    let out = result?;
                    let ty = self.type_of_place(out)?;
                    return self.walk_selectors(out, ty, selectors, e.span);
                }
                let result = self.result_type(call)?;
                let out = self.temp(result);
                self.call(call, Some(out))?;
                // [6]: "such a selection is an expression only: it cannot be the target
                // of `:=`". Nothing here enforces that, and nothing needs to — a target
                // is lowered by `place_of`, which only accepts a designator, so the
                // grammar has already ruled it out.
                self.walk_selectors(out, result, selectors, e.span)
            }
            ExprKind::Binary { op, left, right } => self.binary(e, *op, left, right, want),
        }
    }

    fn constant(&mut self, k: ir::ConstId, ty: Option<ir::TypeId>) -> Option<ir::Place> {
        let p = self.temp(ty?);
        self.push(ir::Instr::Load {
            dst: p,
            constant: k,
        });
        Some(p)
    }

    fn string_type(&mut self) -> Option<ir::TypeId> {
        let ch = self.low.ir_types.intern(ir::IrType::Char);
        Some(self.low.ir_types.intern(ir::IrType::RefArray(ch)))
    }

    fn binary(
        &mut self,
        e: &Expr,
        op: BinOp,
        left: &Expr,
        right: &Expr,
        want: Option<ir::TypeId>,
    ) -> Option<ir::Place> {
        let bool_ = self.low.ir_types.intern(ir::IrType::Bool);
        // `and` and `or` are control flow, not instructions: [6] makes them
        // short-circuit, so the right operand must not be evaluated at all.
        if matches!(op, BinOp::And | BinOp::Or) {
            let out = self.temp(bool_);
            let l = self.value(left, Some(bool_))?;
            self.push(ir::Instr::Copy { dst: out, src: l });
            let other = self.fresh_label();
            let done = self.fresh_label();
            let (then_to, else_to) = match op {
                BinOp::And => (other, done),
                _ => (done, other),
            };
            self.end_block(
                ir::Instr::BrIf {
                    cond: out,
                    then_to,
                    else_to,
                },
                other,
            );
            let r = self.value(right, Some(bool_))?;
            self.push(ir::Instr::Copy { dst: out, src: r });
            self.end_block(ir::Instr::Br { to: done }, done);
            return Some(out);
        }

        if let Some((cmp, swap)) = comparison(op) {
            // The operands' own type, which is not the result's: `a < b` is a `bool`
            // whatever `a` is.
            let operand = self
                .low
                .expr_ty(left, None)
                .or_else(|| self.low.expr_ty(right, None));
            // "An `int` acts as a `fixed` of scale 0 when mixed with fixed values" [7.4],
            // and a comparison is one of the places they mix: `seen < 2` with `seen` a
            // `Version` is the plainest case. Each side is converted on its own, because
            // either may be the `int` one -- and typing the `int` side at the other's
            // `fixed` type, which is what this did before, stored a bare word where a
            // reference belongs.
            let mixed = self.wants_fixed(operand);
            let l = if mixed && self.is_int_expr(left) {
                self.fixed_arg(left)?
            } else {
                self.value(left, operand)?
            };
            let r = if mixed && self.is_int_expr(right) {
                self.fixed_arg(right)?
            } else {
                self.value(right, operand)?
            };
            let (l, r) = if swap { (r, l) } else { (l, r) };
            let out = self.temp(bool_);
            if op == BinOp::Identical {
                self.push(ir::Instr::Same {
                    dst: out,
                    left: l,
                    right: r,
                });
            } else {
                self.push(ir::Instr::Compare {
                    op: cmp,
                    dst: out,
                    left: l,
                    right: r,
                });
            }
            return Some(out);
        }

        let ty = self.low.expr_ty(e, want)?;
        // A decimal operand carries its **own** scale, which the result's type does not
        // give: [7.4] makes the scales of a product add and those of a quotient add, so
        // typing both operands at the result's type would make a literal operand arrive
        // with the wrong scale and the arithmetic below wrong.
        let (lw, rw) = if self.low.ir_types.is_decimal(ty) {
            (
                self.low.expr_ty(left, Some(ty)),
                self.low.expr_ty(right, Some(ty)),
            )
        } else {
            (Some(ty), Some(ty))
        };
        // [7.4] again, for arithmetic: `price + 1` mixes the two and the `int` side has to
        // become a scale-0 `fixed` before the runtime sees it.
        let mixed = self.low.ir_types.is_decimal(ty);
        let l = if mixed && self.is_int_expr(left) {
            self.fixed_arg(left)?
        } else {
            self.value(left, lw)?
        };
        let r = if mixed && self.is_int_expr(right) {
            self.fixed_arg(right)?
        } else {
            self.value(right, rw)?
        };
        let site = self.site(e.span);
        if self.low.ir_types.is_decimal(ty) {
            if op == BinOp::Divide {
                return self.divide(l, r, ty, site);
            }
            let dec = match op {
                BinOp::Add => ir::DecOp::Add,
                BinOp::Subtract => ir::DecOp::Sub,
                BinOp::Multiply => ir::DecOp::Mul,
                // `div` and `mod` are integer-only [7.3]; the checker rejects them here.
                _ => {
                    self.low.failed = true;
                    return None;
                }
            };
            // "Intermediate results of `+`, `-` and `*` are exact however many digits
            // they need" [7.4], so the result carries its own scale and not the
            // destination's: addition and subtraction take "the larger of the two
            // scales", and for multiplication "the scales add". Typing it at the
            // destination's scale instead would hide the rescale the assignment owes,
            // and with it the `LostPrecision` the assignment is where to check.
            let exact = match (self.place_scale(l), self.place_scale(r)) {
                (Some(a), Some(b)) if dec == ir::DecOp::Mul => Some(a.saturating_add(b)),
                (Some(a), Some(b)) => Some(a.max(b)),
                _ => None,
            };
            let exact_ty = self.rescaled(ty, exact);
            let out = self.temp(exact_ty);
            // [8.4]: an add or subtract costs the larger operand's limb count, a
            // multiply the product. Neither is known until it runs, because an
            // intermediate has no declared precision [7.4].
            let event = match dec {
                ir::DecOp::Add | ir::DecOp::Sub => steps::Event::FixedAddSub,
                ir::DecOp::Mul => steps::Event::FixedMulDiv,
            };
            self.charge_fixed_op(event, l, r);
            self.push(ir::Instr::Dec {
                op: dec,
                dst: out,
                left: l,
                right: r,
                site,
            });
            return Some(out);
        }
        {
            let out = self.temp(ty);
            let int = match op {
                BinOp::Add => ir::IntOp::Add,
                BinOp::Subtract => ir::IntOp::Sub,
                BinOp::Multiply => ir::IntOp::Mul,
                BinOp::Div => ir::IntOp::Div,
                BinOp::Mod => ir::IntOp::Mod,
                // `/` on integers is `divide(a, b, s)` in the library, not an operator.
                _ => {
                    self.low.failed = true;
                    return None;
                }
            };
            self.push(ir::Instr::Int {
                op: int,
                dst: out,
                left: l,
                right: r,
                site,
            });
            Some(out)
        }
    }

    /// `a / b`: the quotient at a scale [7.4] fixes, and a rounding step.
    ///
    /// "Division `/` gives the quotient at the sum of the two scales, as multiplication
    /// does... If the quotient is not exact at that scale, non-zero digits are lost, and
    /// this is a rounding step." Under single rounding the scale is instead the smaller
    /// of that sum and the destination's, so the assignment that follows loses nothing
    /// more — which is the whole of [7.4]'s "single rounding" rule, and the reason the
    /// scale is on the instruction rather than derived from the operands.
    fn divide(
        &mut self,
        l: ir::Place,
        r: ir::Place,
        ty: ir::TypeId,
        site: ir::Site,
    ) -> Option<ir::Place> {
        let sum = self.place_scale(l)?.saturating_add(self.place_scale(r)?);
        let scale = match self.single_scale {
            Some(destination) => sum.min(destination),
            None => sum,
        };
        // The result's type carries the scale the quotient actually has, so that a
        // following rescale can tell whether there is anything to do.
        let quotient = self.rescaled(ty, Some(scale));
        let out = self.temp(quotient);
        self.charge_fixed_op(steps::Event::FixedMulDiv, l, r);
        self.push(ir::Instr::DecDiv {
            dst: out,
            left: l,
            right: r,
            scale,
            // The `/` operator never names a mode; only `divide(a, b, k, mode)` does.
            mode: None,
            rounded: self.rounded,
            site,
        });
        Some(out)
    }

    /// Lower a call, with `dst` the place its result goes into.
    /// The declared result type of a call's callee.
    fn result_type(&mut self, call: &Call) -> Option<ir::TypeId> {
        let module = self.home_of(call);
        let result = self
            .low
            .facts
            .sigs
            .get(&module, &call.callee.name.text)
            .and_then(|s| s.result);
        match result {
            Some(id) => Some(self.low.ty(id)),
            None => {
                // A library name or a built-in: `callee_and_args` would report the same
                // thing, but it has not run yet and the temporary is needed first.
                self.low
                    .not_yet(call.span, &format!("a call to `{}`", call.callee.name.text));
                None
            }
        }
    }

    // -- [9.5] The polymorphic numeric built-ins ---------------------------

    /// The compiler-checked numeric names of [9.5] and [9.2], if this call is one.
    ///
    /// [9] makes them "polymorphic built-ins checked by the compiler", which is also why
    /// lowering owns them: `divide(a, b, k)` has a result scale that is in neither of its
    /// operands, `min` on `fixed` gives "the larger scale of its operands", and `scaleOf`
    /// is "a constant `int`". None of those is a shape a signature can state, so none of
    /// them can be lowered as an ordinary call to a declared procedure.
    ///
    /// `None` means "not one of these"; `Some(None)` means it is and the program was
    /// refused, with the refusal already reported.
    fn builtin(&mut self, call: &Call, want: Option<ir::TypeId>) -> Option<Option<ir::Place>> {
        if self.home_of(call) != alm_core::library::MODULE {
            return None;
        }
        let name = call.callee.name.text.as_str();
        const NUMERIC: [&str; 15] = [
            "abs",
            "min",
            "max",
            "sign",
            "power",
            "floor",
            "ceiling",
            "truncate",
            "units",
            "fromUnits",
            "divide",
            "rescale",
            "scaleOf",
            "fixedStr",
            "strFixed",
        ];
        // `spawn` is checked by the compiler like the numeric ones -- its result type
        // depends on whether the body has an inbox [8.1], which no signature states -- and
        // its first argument is a procedure *name*, so it cannot go through the ordinary
        // argument path either.
        if name == "spawn" {
            return Some(self.spawn(call));
        }
        // `send` and `receive` [8.2]. Both carry the message type `R`, which the *queue's*
        // type names and neither argument's does, so neither can be an ordinary library
        // call the way `spawn` and `sync` are.
        if name == "send" {
            return Some(self.send(call, false));
        }
        if name == "answer" {
            return Some(self.send(call, true));
        }
        if name == "replyTo" {
            return Some(self.reply_to(call, want));
        }
        if matches!(
            name,
            "cancel" | "disown" | "awaitEnd" | "ended" | "closing" | "failed"
        ) {
            return Some(self.handle_op(call, name));
        }
        if name == "receive" || name == "await" {
            return Some(self.receive(call, name == "await"));
        }
        // The view operations of [8.12]. `ended` is here only when its argument is a view:
        // `ended(h)` is a different procedure under the same name, told apart by the type
        // the checker recorded.
        if matches!(
            name,
            "newView" | "publish" | "latest" | "version" | "awaitChange"
        ) || (name == "ended" && self.arg_is_view(call))
        {
            return Some(self.view_op(call, name, want));
        }
        // `self(queue)` and `link(h)` [8.2], [8.10]. Ordinary library calls, but not on the
        // ordinary path: both answer a `mailbox of R` whose `R` comes from the argument's
        // type, and the library table carries arities rather than types.
        if name == "self" || name == "link" {
            return Some(self.own_or_link(call, name, want));
        }
        // `round()` [9.6]. The other four of [9.6] are ordinary library calls on the
        // general path; this one is here because [8.4] charges it a step of its own, and
        // because its result is a `Round` -- a `fixed(36, 0)` -- whose type the context
        // holds rather than the call.
        if name == "round" {
            return Some(self.round(call));
        }
        if !NUMERIC.contains(&name) {
            return None;
        }
        Some(self.numeric(call, name, want))
    }

    /// `round()` [9.6]: "the number of the current round as a `Round`".
    ///
    /// The charge sits in front of the call, where ir §3.8 puts one, and the result is a
    /// reference to a decimal object like every other `fixed` result (abi §5).
    fn round(&mut self, call: &Call) -> Option<ir::Place> {
        let site = self.site(call.span);
        if !call.args.is_empty() {
            self.low.gave_up(call.span, "a `round` with arguments");
            return None;
        }
        let ty = self.round_type();
        self.charge(steps::Event::TaskOperation);
        self.library_call("round", &[], ty, site)
    }

    /// `Round` and `Version`, which [9.6] and [8.12] both make `fixed(36, 0)`.
    fn round_type(&mut self) -> ir::TypeId {
        self.low.ir_types.intern(ir::IrType::Fixed {
            precision: 36,
            scale: 0,
        })
    }

    /// `self(queue)` and `link(h)` [8.2], [8.10]: the task's own queue, or a child's.
    ///
    /// Both answer the word the argument already holds -- a handle and a generation, as
    /// abi §12.4 packs one -- so the runtime's work is to check it, and the compiler's is
    /// to give the result the `mailbox of R` type the checker worked out. The type comes
    /// from the context because that is where it is: a mailbox is written at the parameter
    /// or variable that receives it, never at this call.
    fn own_or_link(
        &mut self,
        call: &Call,
        name: &str,
        want: Option<ir::TypeId>,
    ) -> Option<ir::Place> {
        let site = self.site(call.span);
        if call.args.len() != 1 {
            self.low
                .gave_up(call.span, &format!("`{name}` with the wrong arity"));
            return None;
        }
        let arg = self.value(&call.args[0], None)?;
        let Some(ty) = want else {
            // Nothing takes a mailbox but a parameter or a variable of that type, so a
            // call whose result has no wanted type is one whose result goes nowhere.
            self.low.gave_up(
                call.span,
                &format!("`{name}` whose result has no type to be stored at"),
            );
            return None;
        };
        // [8.4] prices `link` at one step and gives `self` no row: `self` renames a value
        // the task already holds. The charge sits immediately before the call, which is
        // where ir §3.8 puts one for an event an instruction realizes.
        if name == "link" {
            self.charge(steps::Event::TaskOperation);
        }
        self.library_call(name, &[arg], ty, site)
    }

    /// The handle operations of [8.10]: `cancel`, `disown`, `awaitEnd`, `ended`,
    /// `closing`, `failed`.
    ///
    /// Ordinary library calls, each priced by [8.4]'s one-step row, so each needs the
    /// charge in front of its call -- which is the only reason they are not on the ordinary
    /// argument path.
    fn handle_op(&mut self, call: &Call, name: &str) -> Option<ir::Place> {
        let site = self.site(call.span);
        if call.args.len() != 1 {
            self.low
                .gave_up(call.span, &format!("`{name}` with the wrong arity"));
            return None;
        }
        let handle = self.value(&call.args[0], None)?;
        self.charge(steps::Event::TaskOperation);
        let answers = matches!(name, "ended" | "closing" | "failed");
        if !answers {
            self.push(ir::Instr::Call {
                dst: None,
                module: alm_core::library::MODULE.to_owned(),
                name: name.to_owned(),
                args: vec![handle],
                site,
            });
            return None;
        }
        let bool_ = self.low.ir_types.intern(ir::IrType::Bool);
        self.library_call(name, &[handle], bool_, site)
    }

    /// Is this parameter an `inbox of R`? [8.1] binds such a first parameter itself.
    fn param_is_inbox(&self, p: &crate::sig::Param) -> bool {
        let crate::sig::Param::Value(Some(id)) = p else {
            return false;
        };
        matches!(
            self.low.types.kind(self.low.types.underlying(*id)),
            TypeKind::Inbox(_)
        )
    }

    /// `send(mb, m)` and `answer(r, m)` [8.2].
    ///
    /// No charge is emitted. [8.4] prices both at "the copy price of the objects copied",
    /// and that count does not exist until the graph has been walked -- the same
    /// arrangement a release has, where the runtime charges after the walk (ADR-006). The
    /// statement charge the call sits inside is emitted as for any statement.
    ///
    /// `answer` is priced identically and not at a step more: [8.4] lists it beside `new`
    /// and `send` in the copy-price row, and `replyTo` is the one-step operation.
    fn send(&mut self, call: &Call, reply: bool) -> Option<ir::Place> {
        let site = self.site(call.span);
        let target = self.value(&call.args[0], None)?;
        let message = self.value(&call.args[1], None)?;
        let ty = self.message_type(&call.args[0])?;
        self.push(ir::Instr::Send {
            target,
            message,
            ty,
            reply,
            site,
        });
        None
    }

    /// `replyTo(queue)` and `replyTo(queue, n)` [8.2]: an address that takes `n` answers.
    ///
    /// The one-argument form is the two-argument form with a 1, supplied here: [8.2] makes
    /// `replyTo(queue)` "a reply ... that takes one answer", so there is one rule and one
    /// entry point, and the runtime never has to guess which form was written.
    fn reply_to(&mut self, call: &Call, want: Option<ir::TypeId>) -> Option<ir::Place> {
        let site = self.site(call.span);
        let queue = self.value(&call.args[0], None)?;
        let int = self.low.ir_types.intern(ir::IrType::Int);
        let count = match call.args.get(1) {
            Some(n) => self.value(n, Some(int))?,
            None => {
                let one = self.temp(int);
                let constant = self.low.constants.intern(ir::Constant::Int(1));
                self.push(ir::Instr::Load { dst: one, constant });
                one
            }
        };
        let Some(ty) = want else {
            self.low.gave_up(
                call.span,
                "a `replyTo` whose result has no type to be stored at",
            );
            return None;
        };
        // [8.4] prices `replyTo` at one step.
        self.charge(steps::Event::TaskOperation);
        self.library_call("replyTo", &[queue, count], ty, site)
    }

    /// `receive(inbox, m)` [8.2].
    fn receive(&mut self, call: &Call, wait: bool) -> Option<ir::Place> {
        let site = self.site(call.span);
        let inbox = self.value(&call.args[0], None)?;
        let into = self.value(&call.args[1], None)?;
        let ty = self.message_type(&call.args[0])?;
        let bool_ = self.low.ir_types.intern(ir::IrType::Bool);
        let out = self.temp(bool_);
        self.push(ir::Instr::Receive {
            dst: out,
            inbox,
            into,
            ty,
            wait,
            site,
        });
        Some(out)
    }

    /// The `ref R` a queue carries, as an IR type [8.2].
    ///
    /// Taken from the *queue's* type and not from the message argument's: the two agree by
    /// now -- the checker has said so -- and the queue is the one that names `R` in the
    /// program text, so a mismatch anywhere else has already been reported against the line
    /// that has to change.
    ///
    /// `ref R` and not `R`, because the backend asks for the descriptor of a place that
    /// holds a reference and `descriptor_of` is what unwraps it (abi §13).
    fn message_type(&mut self, queue: &Expr) -> Option<ir::TypeId> {
        let crate::check::Typed::Known(id) = self.low.facts.of(queue) else {
            self.low
                .gave_up(queue.span, "a queue whose type the checker did not record");
            return None;
        };
        let under = self.low.types.underlying(id);
        let r = match self.low.types.kind(under) {
            TypeKind::Inbox(r)
            | TypeKind::Mailbox(r)
            | TypeKind::Task(Some(r))
            | TypeKind::Reply(r) => *r,
            _ => {
                self.low
                    .gave_up(queue.span, "a queue whose message type is not known");
                return None;
            }
        };
        let reference = self.low.types.find(&TypeKind::Ref(r))?;
        Some(self.low.ty(reference))
    }

    /// Is this call's first argument a `view of R`? What tells `ended(v)` from `ended(h)`.
    fn arg_is_view(&self, call: &Call) -> bool {
        let Some(arg) = call.args.first() else {
            return false;
        };
        let crate::check::Typed::Known(id) = self.low.facts.of(arg) else {
            return false;
        };
        matches!(
            self.low.types.kind(self.low.types.underlying(id)),
            TypeKind::View(_)
        )
    }

    /// The `R` a view end carries, as the `ref R` the runtime walks.
    fn view_type(&mut self, end: &Expr) -> Option<ir::TypeId> {
        let crate::check::Typed::Known(id) = self.low.facts.of(end) else {
            self.low
                .gave_up(end.span, "a view whose type the checker did not record");
            return None;
        };
        let under = self.low.types.underlying(id);
        let r = match self.low.types.kind(under) {
            TypeKind::View(r) | TypeKind::Publisher(r) => *r,
            _ => {
                self.low
                    .gave_up(end.span, "a view whose record type is not known");
                return None;
            }
        };
        let reference = self.low.types.find(&TypeKind::Ref(r))?;
        Some(self.low.ty(reference))
    }

    /// The view operations of [8.12].
    ///
    /// Four of the six are ordinary library calls with a charge in front, for the reason
    /// the handle operations are: [8.4] gives `newView`, `latest`, `version` and
    /// `awaitChange` a row each in the thirteen one-step task operations. `publish` is an
    /// instruction, because it carries the published type and is priced by the runtime
    /// after the walk. `ended(v)` is emitted under `view$ended`, the name abi §12.1 gives
    /// it, so that one symbol does not have to guess which `ended` was written.
    fn view_op(&mut self, call: &Call, name: &str, want: Option<ir::TypeId>) -> Option<ir::Place> {
        let site = self.site(call.span);
        if name == "publish" {
            let publisher = self.value(&call.args[0], None)?;
            let root = self.value(&call.args[1], None)?;
            let ty = self.view_type(&call.args[0])?;
            self.push(ir::Instr::Publish {
                publisher,
                root,
                ty,
                site,
            });
            return None;
        }
        if name == "newView" {
            let publisher = self.value(&call.args[0], None)?;
            let view = self.value(&call.args[1], None)?;
            // [8.4]'s one-step row. The charge sits in front of the call, which is where
            // ir §3.8 puts one for an event an instruction realizes.
            self.charge(steps::Event::TaskOperation);
            self.push(ir::Instr::Call {
                dst: None,
                module: alm_core::library::MODULE.to_owned(),
                name: "newView".to_owned(),
                args: vec![publisher, view],
                site,
            });
            return None;
        }
        let view = self.value(&call.args[0], None)?;
        let mut args = vec![view];
        if name == "awaitChange" {
            // `seen` is a `Version`, a `fixed(36, 0)`, so it arrives as a reference to a
            // decimal object like any other `fixed` argument.
            let seen = self.value(&call.args[1], None)?;
            args.push(seen);
        }
        self.charge(steps::Event::TaskOperation);
        let ty = match name {
            // `latest` answers the `ref R` the view carries, which the checker worked out
            // and the context holds -- a version is stored at a variable of that type.
            "latest" => match want {
                Some(ty) => ty,
                None => {
                    self.low.gave_up(
                        call.span,
                        "a `latest` whose result has no type to be stored at",
                    );
                    return None;
                }
            },
            "ended" => self.low.ir_types.intern(ir::IrType::Bool),
            // `version` and `awaitChange` answer a `Version`, which is a `fixed(36, 0)`
            // [8.12] -- the type the *call* answers, not the type the destination wants.
            // Reading it from the context instead wrote a decimal object's address into an
            // `int` variable for `n := version(v)`, silently: the ABI hands a `fixed` back
            // through a pointer (abi §5, §11.1), and nothing but the type told the two
            // apart. With the real type here, [7.4]'s conversion happens where it belongs,
            // at the assignment.
            _ => self.round_type(),
        };
        let symbol = if name == "ended" { "view$ended" } else { name };
        self.library_call(symbol, &args, ty, site)
    }

    /// `spawn(body, args...)` [8.1].
    ///
    /// The body is an address, as a procedure argument is [7.2], and the handle comes back
    /// through `%out` like any other result (abi §5, §12). Nothing here decides the task's
    /// number: [8.1] assigns numbers "at the boundary at the end of the round in which
    /// tasks are created", so what the call does is ask for a task, and the runtime's step
    /// 4 is what makes one.
    fn spawn(&mut self, call: &Call) -> Option<ir::Place> {
        let site = self.site(call.span);
        if call.args.is_empty() {
            // The checker has reported this; lowering only has to not read args[0].
            self.low.gave_up(call.span, "a `spawn` with no body");
            return None;
        }
        let ExprKind::Designator(d) = &call.args[0].kind else {
            // The checker has already reported this; lowering only has to not invent one.
            self.low
                .gave_up(call.args[0].span, "a task body that is not a name");
            return None;
        };
        let module = d
            .base
            .module
            .as_ref()
            .map_or_else(|| self.emitted_self(), |m| self.emitted_module(&m.text));
        let Some(sig) = self.low.facts.sigs.get(&module, &d.base.name.text).cloned() else {
            self.low
                .gave_up(call.args[0].span, "a task body with no signature");
            return None;
        };
        // "If its first parameter has type `inbox of R` ... the task has an inbox and the
        // parameter is bound to it" [8.1] -- bound by the *runtime*, which is why it is not
        // an argument of the call: an inbox "can be used only by the task that owns it"
        // [8.2], so the one value that could be passed is one the caller must not have.
        let inbox = matches!(
            sig.params.first().map(|p| self.param_is_inbox(p)),
            Some(true)
        );
        let bound = usize::from(inbox);
        // "The remaining parameters are bound to the arguments" [8.1]. The declared types
        // are the signature's and not the call's: an argument's own type may be a named
        // type of the same shape, and what the runtime does with the word is decided by
        // what the *parameter* is.
        let declared: Vec<crate::sig::Param> = sig.params.iter().skip(bound).cloned().collect();
        let mut args: Vec<ir::SpawnArg> = Vec::with_capacity(declared.len());
        for (i, a) in call.args.iter().skip(1).enumerate() {
            let want = match declared.get(i) {
                Some(crate::sig::Param::Value(t)) => t.map(|t| self.low.ty(t)),
                // "A procedure cannot be a `spawn` argument" is not a rule [8.1] states,
                // but [7.2] makes procedures second-class and a body is reached by name,
                // so there is nothing a second task could be given. The checker reports it.
                _ => {
                    self.low
                        .gave_up(a.span, "a `spawn` argument that is not a value");
                    return None;
                }
            };
            let place = self.value(a, want)?;
            let ty = want?;
            args.push(ir::SpawnArg {
                word: place,
                kind: self.spawn_argument_kind(ty, a.span)?,
            });
        }
        let task = self.low.ir_types.intern(ir::IrType::Task);
        let out = self.temp(task);
        // [8.4] prices a `spawn` at "1 plus the copy price of the copied arguments". This
        // is the 1; the copy price is charged by the runtime, after the walk, for the
        // reason a `send`'s is (ADR-006).
        self.charge_fixed(steps::Event::Spawn, steps::cost::SPAWN_BASE);
        self.push(ir::Instr::Spawn {
            dst: out,
            module,
            name: d.base.name.text.clone(),
            inbox,
            args,
            site,
        });
        Some(out)
    }

    /// What the runtime does with one `spawn` argument's word (abi §12.4).
    ///
    /// `Some(ty)` is "copy the graph through this descriptor" and `None` is "pass the word
    /// through", which is [8.1]'s own division: "Plain data is copied as a message is
    /// copied (8.2), and `reply` and `view` values are copied by identity."
    fn spawn_argument_kind(
        &mut self,
        ty: ir::TypeId,
        span: alm_core::span::Span,
    ) -> Option<ir::SpawnKind> {
        let under = self.low.ir_types.underlying(ty);
        match self.low.ir_types.get(under) {
            // Plain data behind a reference: the graph is copied, and the descriptor of
            // the *reference* type is what names the object on the other side (abi §13).
            ir::IrType::Ref(_) | ir::IrType::RefArray(_) => Some(ir::SpawnKind::Graph(ty)),
            // "A `mailbox` argument names a task and makes the new task a holder of it
            // (8.10)" [8.1]. A word like the ones below, but the runtime has to know which
            // words are handles: the holder graph is built from exactly these.
            ir::IrType::Mailbox(_) => Some(ir::SpawnKind::Mailbox),
            // One word, and its own identity: "`reply` and `view` values are copied by
            // identity" [8.1], and a scalar is its own value.
            // "`reply` and `view` values are copied by identity" [8.1], and a scalar is
            // its own value. A `view` is one word like the rest and still needs a kind of
            // its own: [8.12] clause (d) records the tasks a view was given to, so the
            // runtime must be able to tell this word from an `int`.
            ir::IrType::View(_) => Some(ir::SpawnKind::ViewWord),
            ir::IrType::Int
            | ir::IrType::Bool
            | ir::IrType::Char
            | ir::IrType::Byte
            | ir::IrType::Reply(_) => Some(ir::SpawnKind::Word),
            // "An `inbox` or a `task` cannot be an argument" [8.1]; the checker reports it,
            // and lowering one would hand another task a queue it must not have.
            ir::IrType::Inbox(_) | ir::IrType::Task => {
                self.low
                    .gave_up(span, "an `inbox` or a `task` as a `spawn` argument");
                None
            }
            // "A `File`, `Listener` or `publisher` argument must be a variable. It is
            // **moved**: the variable becomes `nil` when the call succeeds" [8.1], [8.12].
            // The checker has already required the variable; what is left is to tell the
            // runtime to empty it.
            ir::IrType::File | ir::IrType::Listener | ir::IrType::Publisher(_) => {
                Some(ir::SpawnKind::Moved)
            }
            other => {
                let what = match other {
                    ir::IrType::Fixed { .. } => {
                        "a `fixed`, whose limbs are heap storage                                                  with no descriptor of their own"
                    }
                    ir::IrType::Tap(_) | ir::IrType::TapArray(_) => {
                        "a `tap`, which would name an object in another task's heap"
                    }
                    _ => "a value of this type",
                };
                self.low
                    .not_yet(span, &format!("{what}, as a `spawn` argument"));
                None
            }
        }
    }

    fn numeric(&mut self, call: &Call, name: &str, want: Option<ir::TypeId>) -> Option<ir::Place> {
        let site = self.site(call.span);
        match name {
            // "the scale of the `fixed` expression `x`, as a constant `int`" [9.5]. A
            // constant expression, so the argument is **not** evaluated: it is read for
            // its type and nothing else (amendment A-004).
            "scaleOf" => {
                let ty = self.low.expr_ty(&call.args[0], None)?;
                let scale = self.scale_of(ty)?;
                let k = self
                    .low
                    .constants
                    .intern(ir::Constant::Int(i64::from(scale)));
                let int = self.low.ir_types.intern(ir::IrType::Int);
                self.constant(k, Some(int))
            }
            // "the quotient of `a` and `b` as a `fixed` of scale `k`, rounded once"
            // [9.5]. The one built-in that is already an instruction: `ddiv` carries the
            // scale for exactly this reason.
            "divide" => {
                let k = self.folded(&call.args[2])?;
                let mode = self.mode_arg(call, 3)?;
                let l = self.fixed_arg(&call.args[0])?;
                let r = self.fixed_arg(&call.args[1])?;
                let scale = self.step_scale(k, mode);
                let ty = self.fixed_result(want, scale)?;
                let out = self.temp(ty);
                self.charge_fixed_op(steps::Event::FixedMulDiv, l, r);
                self.push(ir::Instr::DecDiv {
                    dst: out,
                    left: l,
                    right: r,
                    scale,
                    mode,
                    rounded: self.rounded,
                    site,
                });
                Some(out)
            }
            // "`x` as a `fixed` of scale `k`" [9.5], which is what the one rounding
            // instruction does.
            "rescale" => {
                let k = self.folded(&call.args[1])?;
                let mode = self.mode_arg(call, 2)?;
                let src = self.fixed_arg(&call.args[0])?;
                let scale = self.step_scale(k, mode);
                let ty = self.fixed_result(want, scale)?;
                let out = self.temp(ty);
                self.push(ir::Instr::Rescale {
                    dst: out,
                    src,
                    scale,
                    mode,
                    rounded: self.rounded,
                    site,
                });
                Some(out)
            }
            // "the exact `fixed` of scale `k` (a constant) whose value is `n` divided by
            // 10 to the power `k`" [9.5]: the coefficient is `n` and the scale is `k`,
            // so nothing is computed and nothing can be lost.
            "fromUnits" => {
                let k = self.folded(&call.args[1])?;
                let int = self.low.ir_types.intern(ir::IrType::Int);
                let n = self.value(&call.args[0], Some(int))?;
                let scale = self.int_const(k)?;
                let ty = self.fixed_result(want, k)?;
                self.emitted("fixed$fromUnits", &[n, scale], ty, site)
            }
            // "`b` to the power `e`" [9.5].
            "power" => self.power(call, site),
            // "on `int` or `fixed`. For `fixed` the result has the larger scale of its
            // operands. `abs` of the smallest `int` raises `Overflow`" [9.5].
            "abs" => {
                let arg = &call.args[0];
                if self.is_int_expr(arg) {
                    let int = self.low.ir_types.intern(ir::IrType::Int);
                    let x = self.value(arg, Some(int))?;
                    return self.emitted("int$abs", &[x], int, site);
                }
                let x = self.fixed_arg(arg)?;
                let scale = self.place_scale(x)?;
                let ty = self.fixed_result(want, scale)?;
                self.emitted("fixed$abs", &[x], ty, site)
            }
            "min" | "max" => {
                let int = self.low.ir_types.intern(ir::IrType::Int);
                if self.is_int_expr(&call.args[0]) && self.is_int_expr(&call.args[1]) {
                    let a = self.value(&call.args[0], Some(int))?;
                    let b = self.value(&call.args[1], Some(int))?;
                    let helper = if name == "min" { "int$min" } else { "int$max" };
                    return self.emitted(helper, &[a, b], int, site);
                }
                let a = self.fixed_arg(&call.args[0])?;
                let b = self.fixed_arg(&call.args[1])?;
                // "the larger scale of its operands": the chosen value is rescaled to it,
                // which is exact in that direction and so loses nothing.
                let scale = self.place_scale(a)?.max(self.place_scale(b)?);
                let k = self.int_const(scale)?;
                let ty = self.fixed_result(want, scale)?;
                let helper = if name == "min" {
                    "fixed$min"
                } else {
                    "fixed$max"
                };
                self.emitted(helper, &[a, b, k], ty, site)
            }
            // "-1, 0 or 1, by the sign of the `int` or `fixed` `x`" [9.5].
            "sign" => {
                let int = self.low.ir_types.intern(ir::IrType::Int);
                if self.is_int_expr(&call.args[0]) {
                    let x = self.value(&call.args[0], Some(int))?;
                    return self.emitted("int$sign", &[x], int, site);
                }
                let x = self.fixed_arg(&call.args[0])?;
                self.emitted("fixed$sign", &[x], int, site)
            }
            // "the `int` count of the smallest units of the `fixed` `x`" [9.5].
            "units" => {
                let int = self.low.ir_types.intern(ir::IrType::Int);
                if self.is_int_expr(&call.args[0]) {
                    // An `int` is scale 0, so its smallest unit is itself.
                    return self.value(&call.args[0], Some(int));
                }
                let x = self.fixed_arg(&call.args[0])?;
                self.emitted("fixed$units", &[x], int, site)
            }
            // "the `int` nearest to `x` rounding toward minus infinity, toward plus
            // infinity, or toward zero" [9.5]. One procedure and a direction: they differ
            // in nothing else, and three symbols would be three places to get it wrong.
            "floor" | "ceiling" | "truncate" => {
                let int = self.low.ir_types.intern(ir::IrType::Int);
                if self.is_int_expr(&call.args[0]) {
                    // Every one of the three is the identity on an `int`: it is already
                    // the nearest `int` to itself, whichever way the rounding goes.
                    return self.value(&call.args[0], Some(int));
                }
                let x = self.fixed_arg(&call.args[0])?;
                let mode = match name {
                    "floor" => ir::RoundMode::Floor,
                    "ceiling" => ir::RoundMode::Ceiling,
                    _ => ir::RoundMode::Down,
                };
                let m = self.int_const(u32::from(ir::RoundMode::tag(Some(mode))))?;
                self.emitted("fixed$whole", &[x, m], int, site)
            }
            // "the decimal text of a `fixed` value with all its scale digits" [9.2].
            "fixedStr" => {
                let text = self.string_type()?;
                if self.is_int_expr(&call.args[0]) {
                    // A scale-0 value has no fractional digits to write, which is what
                    // `intStr` already produces [9.2].
                    let int = self.low.ir_types.intern(ir::IrType::Int);
                    let x = self.value(&call.args[0], Some(int))?;
                    return self.library_call("intStr", &[x], text, site);
                }
                let x = self.fixed_arg(&call.args[0])?;
                self.emitted("fixed$str", &[x], text, site)
            }
            // "the number written in `s` as an exact `fixed` of scale `k`" [9.2], and
            // one of [7.4]'s rounding steps.
            "strFixed" => {
                let k = self.folded(&call.args[1])?;
                let text = self.string_type()?;
                let s = self.value(&call.args[0], Some(text))?;
                let scale = self.step_scale(k, None);
                let target = self.int_const(scale)?;
                let flag = self.int_const(u32::from(self.rounded))?;
                let ty = self.fixed_result(want, scale)?;
                self.emitted("fixed$parse", &[s, target, flag], ty, site)
            }
            other => {
                self.low.not_yet(call.span, &format!("a call to `{other}`"));
                None
            }
        }
    }

    /// `power(b, e)` [9.5].
    ///
    /// Two different operations under one name. On an `int` the exponent is any `int`,
    /// so the work is a loop the runtime owns; [8.4] prices `int` arithmetic as free and
    /// has no row for it, so the call is all there is to charge. On a `fixed` the
    /// exponent "must be a constant expression" and "the result is exact, its scale is
    /// the scale of `b` times `e`" — so it unrolls into `e - 1` multiplications, each one
    /// charged by [8.4]'s limb-count row. A runtime loop would do that arithmetic
    /// uncharged, and `power(b, 1000)` would cost one step.
    fn power(&mut self, call: &Call, site: ir::Site) -> Option<ir::Place> {
        let int = self.low.ir_types.intern(ir::IrType::Int);
        if self.is_int_expr(&call.args[0]) {
            let b = self.value(&call.args[0], Some(int))?;
            let e = self.value(&call.args[1], Some(int))?;
            return self.emitted("int$power", &[b, e], int, site);
        }
        let e = self.folded(&call.args[1])?;
        let b = self.fixed_arg(&call.args[0])?;
        if e == 0 {
            // "`power(b, 0)` is the `int` 1" [9.5] — an `int`, not a `fixed`, whatever
            // the base's scale is. The base is still evaluated: it is an argument of a
            // call, and evaluating it may raise.
            let one = self.low.constants.intern(ir::Constant::Int(1));
            return self.constant(one, Some(int));
        }
        let unit = self.place_scale(b)?;
        let base_ty = self.type_of_place(b)?;
        let mut acc = b;
        for n in 2..=e {
            let ty = self.rescaled(base_ty, Some(unit * n));
            let out = self.temp(ty);
            self.charge_fixed_op(steps::Event::FixedMulDiv, acc, b);
            self.push(ir::Instr::Dec {
                op: ir::DecOp::Mul,
                dst: out,
                left: acc,
                right: b,
                site,
            });
            acc = out;
        }
        // The result carries its own scale — `unit * e`, which the checker has already
        // held to this compiler's digit limit — and the assignment rescales from it.
        Some(acc)
    }

    /// An argument that must be a `fixed` by the time the runtime sees it.
    ///
    /// "An `int` acts as a `fixed` of scale 0 when mixed with fixed values" [7.4], and a
    /// decimal in the heap is a decimal (abi §11.1): an `int` operand has to become one.
    /// `fromUnits(n, 0)` is exactly that value — the coefficient `n` at scale 0 — so the
    /// conversion is the same procedure and not a second one.
    fn fixed_arg(&mut self, e: &Expr) -> Option<ir::Place> {
        if self.is_int_expr(e) {
            let int = self.low.ir_types.intern(ir::IrType::Int);
            let n = self.value(e, Some(int))?;
            let ty = self.low.ir_types.intern(ir::IrType::Fixed {
                precision: 1,
                scale: 0,
            });
            let site = self.site(e.span);
            let zero = self.int_const(0)?;
            // The conversion itself is free: [8.4] has no row for it, because it is not
            // an operation the program wrote.
            return self.emitted("fixed$fromUnits", &[n, zero], ty, site);
        }
        let want = self.low.expr_ty(e, None);
        self.value(e, want)
    }

    /// Convert a number between the two representations, when that is what a place needs.
    ///
    /// `None` when neither direction applies, which leaves the caller's own handling of a
    /// type mismatch -- taps, borrows and copies -- alone.
    ///
    /// Not charged: [8.4] has no row for a conversion, because it is not an operation the
    /// program wrote. The rescale a non-zero scale needs *is* charged, by the instruction
    /// itself, because losing a digit is a rounding step [7.4].
    fn convert_number(
        &mut self,
        place: ir::Place,
        want: ir::TypeId,
        got: ir::TypeId,
        at: Span,
    ) -> Option<ir::Place> {
        let want_kind = self
            .low
            .ir_types
            .get(self.low.ir_types.underlying(want))
            .clone();
        let got_kind = self
            .low
            .ir_types
            .get(self.low.ir_types.underlying(got))
            .clone();
        let site = self.site(at);
        match (&want_kind, &got_kind) {
            // A `fixed` into an `int`: rescale to 0 if there is a fraction to lose, which
            // is the rounding step, and then take the coefficient as a word.
            (ir::IrType::Int, ir::IrType::Fixed { scale, .. }) => {
                let scale = *scale;
                let src = if scale == 0 {
                    place
                } else {
                    let holds = self.rescaled(got, Some(0));
                    let tmp = self.temp(holds);
                    self.push(ir::Instr::Rescale {
                        dst: tmp,
                        src: place,
                        scale: 0,
                        mode: None,
                        rounded: self.rounded,
                        site,
                    });
                    tmp
                };
                let out = self.temp(want);
                self.push(ir::Instr::ToInt {
                    dst: out,
                    src,
                    site,
                });
                Some(out)
            }
            // An `int` into a `fixed`: the coefficient at scale 0, which is what
            // `fromUnits(n, 0)` is -- the same procedure `fixed_arg` uses, so there is one
            // conversion in the compiler and not two.
            (ir::IrType::Fixed { scale, .. }, ir::IrType::Int) => {
                let scale = *scale;
                let at_zero = self.low.ir_types.intern(ir::IrType::Fixed {
                    precision: 1,
                    scale: 0,
                });
                let zero = self.int_const(0)?;
                let made = self.emitted("fixed$fromUnits", &[place, zero], at_zero, site)?;
                if scale == 0 {
                    return Some(made);
                }
                // The temporary the callee aliases has the *parameter's* type [7.2], and a
                // `fixed`'s scale is part of it: `scaleOf(x)` inside the callee must answer
                // what the parameter declares, not what the argument happened to be. From
                // scale 0 upwards nothing is lost -- "fills in zeros when `k` is larger"
                // [7.4] -- so this rescale can raise nothing.
                let tmp = self.temp(want);
                self.push(ir::Instr::Rescale {
                    dst: tmp,
                    src: made,
                    scale,
                    mode: None,
                    rounded: self.rounded,
                    site,
                });
                Some(tmp)
            }
            _ => None,
        }
    }

    /// Does this destination hold a `fixed`, so that an `int` must be converted [7.4]?
    fn wants_fixed(&self, want: Option<ir::TypeId>) -> bool {
        want.is_some_and(|t| {
            matches!(
                self.low.ir_types.get(self.low.ir_types.underlying(t)),
                ir::IrType::Fixed { .. }
            )
        })
    }

    /// Is this argument an `int` rather than a `fixed`?
    ///
    /// Read from the checker's record, because [7.4] makes the two mix: `min(1, 2v5)`
    /// has one of each, and only the recorded type of each argument says which.
    fn is_int_expr(&mut self, e: &Expr) -> bool {
        self.low
            .expr_ty(e, None)
            .is_some_and(|t| self.low.ir_types.is_int_like(t))
    }

    /// The scale a rounding step rounds to, under [7.4]'s single rounding.
    ///
    /// A step with a named mode is not a rounding step at all — "a call with a mode
    /// rounds as the mode says, never raises `LostPrecision`, and is not affected by
    /// `rounded`" — so single rounding does not reach it and its scale is its own.
    fn step_scale(&self, own: u32, mode: Option<ir::RoundMode>) -> u32 {
        match self.single_scale {
            Some(destination) if mode.is_none() => own.min(destination),
            _ => own,
        }
    }

    /// The type of a `fixed` result of a given scale.
    ///
    /// The destination's precision where there is one, since [7.4] gives an intermediate
    /// no declared precision of its own and the destination is the only bound in sight.
    fn fixed_result(&mut self, want: Option<ir::TypeId>, scale: u32) -> Option<ir::TypeId> {
        let ty = match want {
            Some(w) if self.scale_of(w).is_some() && !self.low.ir_types.is_int_like(w) => w,
            _ => self.low.ir_types.intern(ir::IrType::Fixed {
                precision: scale.max(1),
                scale,
            }),
        };
        Some(self.rescaled(ty, Some(scale)))
    }

    /// A constant `int` in a place of its own, for an argument the source does not write.
    fn int_const(&mut self, n: u32) -> Option<ir::Place> {
        let k = self.low.constants.intern(ir::Constant::Int(i64::from(n)));
        let int = self.low.ir_types.intern(ir::IrType::Int);
        self.constant(k, Some(int))
    }

    /// The value the checker folded for a constant-expression argument.
    ///
    /// Never folded again here: see [`crate::check::Facts::folded`].
    fn folded(&mut self, e: &Expr) -> Option<u32> {
        match self.low.facts.folded.get(&e.span).copied() {
            Some(n) if n >= 0 => u32::try_from(n).ok(),
            _ => {
                self.low
                    .not_yet(e.span, "a constant the checker did not fold");
                None
            }
        }
    }

    /// `open`'s mode argument as the integer abi §12 passes [9.3].
    ///
    /// The scope rule is repeated here for the reason `mode_arg` repeats it: a module may
    /// declare its own `ModeRead` and hide the library's [4.1], and the *name* is what
    /// decides. The checker has already refused anything that is not one of the three, so
    /// a `None` here is a program that failed to check.
    fn open_mode(&mut self, call: &Call) -> Option<ir::Place> {
        let e = call.args.get(1)?;
        let ExprKind::Designator(d) = &e.kind else {
            self.low.not_yet(e.span, "an open mode that is not a name");
            return None;
        };
        let Some(mode) = alm_core::abi::mode::of(&d.base.name.text) else {
            self.low.not_yet(e.span, "an open mode that is not a name");
            return None;
        };
        let k = self.low.constants.intern(ir::Constant::Int(mode));
        let int = self.low.ir_types.intern(ir::IrType::Int);
        self.constant(k, Some(int))
    }

    /// The rounding mode argument at `at`, if the call has one.
    ///
    /// `Some(None)` is "no mode", which [7.4] makes the call a rounding step. The scope
    /// rule is repeated here for the reason `home_of` repeats it: a module may declare
    /// its own `RoundUp` and hide the library's [4.1], and the *name* is what decides.
    fn mode_arg(&mut self, call: &Call, at: usize) -> Option<Option<ir::RoundMode>> {
        let Some(e) = call.args.get(at) else {
            return Some(None);
        };
        let ExprKind::Designator(d) = &e.kind else {
            self.low
                .not_yet(e.span, "a rounding mode that is not a name");
            return None;
        };
        let text = d.base.name.text.as_str();
        let mode = match text {
            "RoundHalfAway" => ir::RoundMode::HalfAway,
            "RoundHalfEven" => ir::RoundMode::HalfEven,
            "RoundDown" => ir::RoundMode::Down,
            "RoundUp" => ir::RoundMode::Up,
            "RoundFloor" => ir::RoundMode::Floor,
            "RoundCeiling" => ir::RoundMode::Ceiling,
            other => {
                self.low
                    .not_yet(e.span, &format!("`{other}` as a rounding mode"));
                return None;
            }
        };
        Some(Some(mode))
    }

    /// Emit a call to one of the runtime helpers the compiler alone names.
    fn emitted(
        &mut self,
        name: &str,
        args: &[ir::Place],
        ty: ir::TypeId,
        site: ir::Site,
    ) -> Option<ir::Place> {
        debug_assert!(
            alm_core::library::EMITTED.iter().any(|l| l.name == name),
            "{name} is not one of the emitted helpers"
        );
        self.library_call(name, args, ty, site)
    }

    /// Emit a call to a `std` procedure, with the arguments lowering chose.
    fn library_call(
        &mut self,
        name: &str,
        args: &[ir::Place],
        ty: ir::TypeId,
        site: ir::Site,
    ) -> Option<ir::Place> {
        let out = self.temp(ty);
        self.push(ir::Instr::Call {
            dst: Some(out),
            module: alm_core::library::MODULE.to_owned(),
            name: name.to_owned(),
            args: args.to_vec(),
            site,
        });
        Some(out)
    }

    /// The slot a call's callee is a procedure parameter of [7.2], if it is one.
    ///
    /// A procedure parameter shadows everything else, as a local does [4.1], and the
    /// checker applies the same order — so a name that is one is never also a procedure
    /// of the module.
    fn procedure_parameter(&self, call: &Call) -> Option<u32> {
        if call.callee.module.is_some() {
            return None;
        }
        let slot = self.named.get(&call.callee.name.text).copied()?;
        matches!(
            self.low.ir_types.get(self.slots[slot as usize].ty),
            ir::IrType::Procedure { .. }
        )
        .then_some(slot)
    }

    fn call(&mut self, call: &Call, dst: Option<ir::Place>) -> Option<()> {
        // Through a procedure parameter: the callee is an address in a slot, not a name
        // [7.2], so there is no signature table entry and no module to resolve.
        if let Some(slot) = self.procedure_parameter(call) {
            let ir::IrType::Procedure {
                params,
                result,
                has_result,
            } = self.low.ir_types.get(self.slots[slot as usize].ty).clone()
            else {
                return None;
            };
            let mut args = Vec::with_capacity(call.args.len());
            for (i, a) in call.args.iter().enumerate() {
                let want = params.get(i).copied().flatten();
                args.push(self.value(a, want)?);
            }
            // A discarded result still needs somewhere to go. abi §5 hands the callee a
            // pointer to the result place and the callee stores through it on every path
            // out, so `void f(x)` on a `proc(...): T` parameter has to pass a temporary
            // and not a null -- the ordinary-call path does this, and this one did not,
            // which made the verifier reject a program [6] allows.
            let dst = match dst {
                Some(place) => Some(place),
                None if has_result => Some(self.temp(result?)),
                None => None,
            };
            let site = self.site(call.span);
            self.push(ir::Instr::CallP {
                dst,
                callee: ir::Place::Slot(slot),
                args,
                site,
            });
            return Some(());
        }
        // A built-in produces a value rather than calling a procedure, so in statement
        // position — `void min(a, b)` [6] — it is lowered and the value discarded.
        if let Some(result) = self.builtin(call, None) {
            let src = result?;
            if let Some(dst) = dst {
                let want = self.type_of_place(dst);
                self.store(dst, src, want, call.span);
            }
            return Some(());
        }
        let (module, name, args) = self.callee_and_args(call)?;
        let site = self.site(call.span);
        // `void f(x)` on a procedure that *has* a result still needs somewhere to put it:
        // abi §5 gives the callee a pointer to the result place and the callee stores
        // through it unconditionally, so a discarded result has to be a temporary and not
        // a null pointer. An owning one is released at the end of the statement (A-011),
        // which is what [6] says happens to a discarded owning result anyway.
        let dst = match dst {
            Some(place) => Some(place),
            None => self
                .low
                .facts
                .sigs
                .get(&module, &name)
                .filter(|sig| sig.has_result)
                .and_then(|sig| sig.result)
                .map(|id| {
                    let ty = self.low.ty(id);
                    self.temp(ty)
                }),
        };
        self.push(ir::Instr::Call {
            dst,
            module,
            name,
            args,
            site,
        });
        Some(())
    }

    /// Which module a call reaches [4.1].
    ///
    /// The same scope rule the checker applies: `std::name` always reaches the library,
    /// another qualification is that module's, and an unqualified name reaches the
    /// library only if nothing in this module hides it. Lowering has to repeat it
    /// because the *name* is what the emitted call carries, and `std::writeLine` and a
    /// module's own `writeLine` are two different symbols.
    fn home_of(&self, call: &Call) -> String {
        if let Some(m) = call.callee.module.as_ref() {
            return self.emitted_module(&m.text);
        }
        let name = &call.callee.name.text;
        let hidden = self.named.contains_key(name)
            || self
                .low
                .facts
                .sigs
                .get(&self.emitted_self(), name)
                .is_some();
        // A signature, a runtime-supplied name with none, or one of [9]'s polymorphic
        // built-ins: `len` is polymorphic over "any array" and so has no signature to
        // find, and the numeric built-ins of [9.5] have result types no signature can
        // state. All three reach the library, and all three can be hidden by a module's
        // own declaration except where [4.1] says otherwise.
        let in_library = self
            .low
            .facts
            .sigs
            .get(alm_core::library::MODULE, name)
            .is_some()
            || alm_core::library::in_runtime(name).is_some()
            || crate::library::lookup(name)
                .is_some_and(|l| l.builtin && l.kind == crate::library::LibraryKind::Procedure);
        if !hidden && in_library {
            return alm_core::library::MODULE.to_owned();
        }
        self.emitted_self()
    }

    /// The name the module being lowered is emitted under.
    ///
    /// Not `self.module`, which is the module the *source* is in: while an instance is
    /// being emitted those differ, and every name that goes into the IR takes this one
    /// [4.4].
    fn emitted_self(&self) -> String {
        self.module.clone()
    }

    /// The instance an alias names, in the copy being emitted.
    ///
    /// A generic module that instantiates another one with its own parameters names a
    /// different instance in each of its copies [4.4], which is why the binding under the
    /// emitted name is tried first; the fallback is for an alias written in a plain
    /// module, where the two names are the same.
    fn alias_instance(&self, written: &str) -> Option<usize> {
        let scope = self.emitted_self();
        self.low
            .types
            .instances
            .of_alias(&scope, written)
            .or_else(|| self.low.types.instances.of_alias(&self.source, written))
    }

    /// The module a written name belongs to in the **IR**: an instance alias resolves to
    /// the instance, whose procedures and exceptions exist once per instance [4.4].
    fn emitted_module(&self, written: &str) -> String {
        if let Some(n) = self.alias_instance(written) {
            return self.low.types.instances.module_name(n);
        }
        if written == self.module {
            return self.emitted_self();
        }
        written.to_owned()
    }

    /// The callee's module-qualified name and its arguments, as places.
    ///
    /// Shared with `defer`, because [5.1] says "a deferred call is an ordinary call":
    /// its arguments are evaluated and bound by exactly the same rules, and the record
    /// differs from a call only in when it runs.
    fn callee_and_args(&mut self, call: &Call) -> Option<(String, String, Vec<ir::Place>)> {
        let module = self.home_of(call);
        debug_assert!(
            self.procedure_parameter(call).is_none(),
            "a call through a procedure parameter is lowered by `call`, not here"
        );
        let mut name = call.callee.name.text.clone();
        // [9.3]'s timeout reads are a second symbol, not a sentinel: "a negative limit
        // raises `NegativeSize`", so no number is left to mean "no limit" (abi §12.1).
        if module == alm_core::library::MODULE
            && matches!(name.as_str(), "readLine" | "readBytes")
            && self
                .low
                .facts
                .sigs
                .get(&module, &name)
                .is_some_and(|s| call.args.len() == s.params.len() + 1)
        {
            name = format!("file${name}");
        }
        let name = name;
        if self.low.facts.sigs.get(&module, &name).is_none() {
            // A polymorphic built-in the runtime supplies: `len` [9] is the one whose
            // parameter no signature can state — "any array" — so the checker owns its
            // rules and there is nothing in `sigs` to read. The call is still an ordinary
            // call (abi §12), and every argument is a pointer to a place whatever its
            // type, so no declared parameter type is needed to lower one.
            // `supplied` and not `in_runtime`: abi §12.1's compiler-only helpers are
            // ordinary procedures of the same ABI, and [9.3]'s timeout reads are reached
            // by name from here rather than by `builtin`, because the source writes the
            // call and only the symbol changes.
            let supplied = module == alm_core::library::MODULE
                && alm_core::library::supplied(&name)
                    .is_some_and(|l| l.params as usize == call.args.len());
            if !supplied {
                // A library name, or a built-in: both arrive with Phase 4 and Phase 6,
                // and lowering one as an ordinary call would emit a call to nothing.
                self.low.not_yet(call.span, &format!("a call to `{name}`"));
                return None;
            }
        }
        let declared: Vec<crate::sig::Param> = self
            .low
            .facts
            .sigs
            .get(&module, &name)
            .map(|s| s.params.clone())
            .unwrap_or_default();
        let mut args = Vec::with_capacity(call.args.len() + 1);
        // [9.3]: "`write(s)` means `write(stdout(), s)` and `readLine()` means
        // `readLine(stdin())`". The stream is supplied here, as a call to `stdout()` or
        // `stdin()` whose result is the first argument -- not as a constant, because
        // "this task's handles" is a question only the runtime can answer, and with the
        // scheduler it will answer it differently in each task.
        let mut declared = declared;
        if module == alm_core::library::MODULE
            && matches!(name.as_str(), "write" | "writeLine" | "readLine")
            && call.args.len() + 1 == declared.len()
        {
            let stream = if name == "readLine" {
                "stdin"
            } else {
                "stdout"
            };
            let want = match declared.first() {
                Some(crate::sig::Param::Value(Some(t))) => self.low.ty(*t),
                _ => return None,
            };
            let site = self.site(call.span);
            args.push(self.library_call(stream, &[], want, site)?);
            declared.remove(0);
        }
        // `open(path, mode)`: the mode is a name the compiler recognises [9.3], not an
        // expression, so it is lowered to the integer abi §12 passes and never evaluated.
        let open_mode = if module == alm_core::library::MODULE && name == "open" {
            Some(self.open_mode(call)?)
        } else {
            None
        };
        for (i, a) in call.args.iter().enumerate() {
            if let (1, Some(mode)) = (i, open_mode) {
                args.push(mode);
                continue;
            }
            // A procedure parameter takes the *name* of a procedure, not a value [7.2]:
            // the argument is an address, which is made here and nowhere else.
            if let Some(crate::sig::Param::Proc {
                params: want,
                result,
                has_result,
            }) = declared.get(i).cloned()
            {
                args.push(self.procedure_argument(a, &want, result, has_result)?);
                continue;
            }
            let want = match declared.get(i) {
                Some(crate::sig::Param::Value(t)) => t.map(|t| self.low.ty(t)),
                _ => None,
            };
            // "An argument that is not a variable is evaluated into a temporary, and the
            // temporary is what is aliased" [7.2] — which `value` already does, since a
            // designator gives its own place and everything else a fresh slot.
            let mut place = self.value(a, want)?;

            // No parameter type at all means one of [9]'s polymorphic built-ins, whose
            // signature no table can state -- `len` is "the length of any array". None of
            // them takes a `tap`: every runtime-supplied procedure takes a reference (abi
            // §5, §12), so a `tap` argument to one still has to be converted, and with no
            // `want` to compare against, nothing did. `len(part)` on a `tap array of char`
            // handed `alm.std.len` the tap word -- a handle and a generation -- as if it
            // were a payload pointer, and the program read wild memory.
            let want = match want {
                Some(w) => Some(w),
                None => self
                    .type_of_place(place)
                    .filter(|got| self.low.ir_types.is_tap(*got))
                    .and_then(|got| self.reference_form(got)),
            };

            // But an alias is only possible when the two are the *same* storage. A
            // `tap` parameter given a `ref` argument is not: taking a tap is an
            // assignment [7.6], and the tap is a different value from the owner. So the
            // argument goes into a temporary of the parameter's type, which is then what
            // the callee aliases. Without this the callee would be handed an owning
            // slot where it expects a tap.
            // [7.4]: "An argument that is a variable must have exactly the type of its
            // parameter (7.2). Any other argument follows the assignment rule." So a
            // `fixed` expression given to an `int` parameter converts, and an `int`
            // expression given to a `fixed` one does too -- in both directions a word and a
            // heap decimal are different representations (abi §11.1), and a `Copy` between
            // them is a type error the IR cannot state. `clang` caught both:
            // `alm_dec_copy(ptr %32)` on an `i64`, and integer arithmetic on two pointers.
            if let (Some(w), Some(got)) = (want, self.type_of_place(place))
                && w != got
                && let Some(converted) = self.convert_number(place, w, got, a.span)
            {
                args.push(converted);
                continue;
            }
            if let (Some(w), Some(got)) = (want, self.type_of_place(place))
                && w != got
            {
                // The temporary **borrows**: it must not be marked as owning, or the
                // frame's release walk would free the caller's object on the way out
                // (`ir.md` §4). That is also what makes the conversion legal in the first
                // place — the parameter position does not own (A-010).
                let tmp = self.borrowing_temp(w);
                let site = self.site(a.span);
                if self.low.ir_types.is_tap(w) {
                    // `ref R` to a `tap R` parameter: taking a tap [7.6].
                    self.push(ir::Instr::Taken {
                        dst: tmp,
                        src: place,
                    });
                } else if self.low.ir_types.is_tap(got) {
                    // `tap R` to a `ref R` parameter: one staleness check here, so that
                    // the callee dereferences a borrow for free (A-010). [8.4] charges
                    // the conversion 1 step, which is the step the callee then does not
                    // pay per dereference.
                    self.charge(steps::Event::TapConvert);
                    self.push(ir::Instr::Borrow {
                        dst: tmp,
                        src: place,
                        site,
                    });
                } else {
                    self.push(ir::Instr::Copy {
                        dst: tmp,
                        src: place,
                    });
                }
                place = tmp;
            }
            args.push(place);
        }
        // A `generic proc` parameter is a call to whatever that instance was given
        // [4.4]: "a procedure parameter is called like any procedure", and the procedure
        // it is, is the argument. Every other callee is already the emitted name, since
        // that is what the signature table was keyed by above.
        match self.bound_procedure(call, &name) {
            Some((m, n)) => Some((m, n, args)),
            None => Some((module, name, args)),
        }
    }

    /// The address of the procedure an argument names, for a `proc(...)` parameter [7.2].
    ///
    /// The argument is a bare name — the checker has already required that and matched
    /// its signature — and it may itself be a procedure parameter of *this* procedure,
    /// which [7.2] allows to be "passed to other procedures": then the address is already
    /// in a slot and is passed on rather than made again.
    fn procedure_argument(
        &mut self,
        arg: &Expr,
        params: &[Option<crate::types::TypeId>],
        result: Option<crate::types::TypeId>,
        has_result: bool,
    ) -> Option<ir::Place> {
        let ExprKind::Designator(d) = &arg.kind else {
            self.low
                .not_yet(arg.span, "a procedure argument that is not a name");
            return None;
        };
        if d.base.module.is_none()
            && let Some(slot) = self.named.get(&d.base.name.text).copied()
            && matches!(
                self.low.ir_types.get(self.slots[slot as usize].ty),
                ir::IrType::Procedure { .. }
            )
        {
            return Some(ir::Place::Slot(slot));
        }
        let mut ps = Vec::with_capacity(params.len());
        for p in params {
            ps.push(p.map(|t| self.low.ty(t)));
        }
        let r = result.map(|t| self.low.ty(t));
        let ty = self.low.ir_types.intern(ir::IrType::Procedure {
            params: ps,
            result: r,
            has_result,
        });
        let dst = self.temp(ty);
        let module = self.emitted_module(
            d.base
                .module
                .as_ref()
                .map_or(self.source.as_str(), |m| m.text.as_str()),
        );
        self.push(ir::Instr::ProcOf {
            dst,
            module,
            name: d.base.name.text.clone(),
        });
        Some(dst)
    }

    /// The procedure a `generic proc` parameter stands for in the instance being
    /// emitted, if this call names one [4.4].
    fn bound_procedure(&self, call: &Call, name: &str) -> Option<(String, String)> {
        if call.callee.module.is_some() {
            return None;
        }
        let entry = self.low.types.instances.get(self.low.instance?)?;
        match entry.bind.get(name)? {
            crate::instance::Argument::Proc(module, name) => Some((module.clone(), name.clone())),
            // A type or a constant parameter: not a callee, and the checker said so.
            _ => None,
        }
    }
}

/// `>` and `>=` have no instruction: the IR has `=`, `<` and `<=` only, so they lower by
/// swapping the operands. The swap is sound because [6] evaluates both operands anyway,
/// left to right — the *evaluation* order is kept by `value` being called in source
/// order, and only the comparison's arguments are exchanged.
fn comparison(op: BinOp) -> Option<(ir::CmpOp, bool)> {
    match op {
        BinOp::Equal => Some((ir::CmpOp::Eq, false)),
        BinOp::Identical => Some((ir::CmpOp::Eq, false)),
        BinOp::Less => Some((ir::CmpOp::Lt, false)),
        BinOp::LessEqual => Some((ir::CmpOp::Le, false)),
        BinOp::Greater => Some((ir::CmpOp::Lt, true)),
        BinOp::GreaterEqual => Some((ir::CmpOp::Le, true)),
        _ => None,
    }
}

/// A `fixed` literal's digits with no leading zero, which `ir.md` §7 requires so that one
/// value has one spelling. `0v50` is digits "050" at scale 2, and "50" is the same value.
fn trim_zeros(digits: &str) -> String {
    let trimmed = digits.trim_start_matches('0');
    if trimmed.is_empty() {
        "0".to_owned()
    } else {
        trimmed.to_owned()
    }
}

impl Body<'_, '_, '_> {
    // -- Exceptions and deferred calls -------------------------------------

    /// `try ... catch A, B do ... catch do ... end` [5.2].
    ///
    /// The region is the unit: it opens, the body runs, and on the normal path it is
    /// left and the handlers are skipped. The **failure** edge is not emitted — an
    /// instruction that fails transfers to the innermost open region's handler table,
    /// which the procedure carries (`ir.md` §3.6). What lowering has to get right is the
    /// region's extent, the handler labels, and the order the handlers appear in, since
    /// [5.2] requires the nameless one last.
    fn try_stmt(&mut self, s: &Stmt, body: &[Stmt], handlers: &[crate::ast::Handler]) {
        if handlers.is_empty() {
            // The grammar requires at least one `catch`; a region with none would also
            // fail verification (`ir.md` §8.5).
            self.low.gave_up(s.span, "a `try` with no handler");
            return;
        }
        let region = self.regions.len() as u32;
        let done = self.fresh_label();
        let entries: Vec<ir::Label> = handlers.iter().map(|_| self.fresh_label()).collect();
        let table: Vec<ir::Handler> = handlers
            .iter()
            .zip(&entries)
            .map(|(h, to)| ir::Handler {
                exceptions: h
                    .exceptions
                    .iter()
                    .map(|q| self.exception_name(q))
                    .collect(),
                to: *to,
            })
            .collect();
        self.regions.push(ir::Region { handlers: table });

        self.push(ir::Instr::TryEnter { region });
        for s in body {
            self.stmt(s);
        }
        self.push(ir::Instr::TryLeave { region });
        // The normal path jumps over every handler. The block that follows is the first
        // handler's, which is why the labels were made before the body was lowered.
        self.end_block(ir::Instr::Br { to: done }, entries[0]);

        for (i, h) in handlers.iter().enumerate() {
            self.in_handler += 1;
            for s in &h.body {
                self.stmt(s);
            }
            self.in_handler -= 1;
            let next = entries.get(i + 1).copied().unwrap_or(done);
            self.end_block(ir::Instr::Br { to: done }, next);
        }
    }

    /// `raise Name`, or a bare `raise` inside a handler [5.1].
    fn raise_stmt(&mut self, s: &Stmt, name: Option<&crate::ast::QIdent>) {
        self.charge(steps::Event::Statement);
        let after = self.fresh_label();
        match name {
            None => {
                if self.in_handler == 0 {
                    // The checker reports this; lowering must not emit a `reraise` with
                    // nothing in flight, which `ir.md` §8.5 forbids.
                    self.low.gave_up(s.span, "a bare `raise` outside a handler");
                    return;
                }
                // "A bare re-`raise` keeps the original record" (`ir.md` §6.3, A-003).
                self.end_block(ir::Instr::Reraise, after);
            }
            Some(q) => {
                let (module, name) = self.exception_name(q);
                let site = self.site(s.span);
                self.end_block(ir::Instr::Raise { module, name, site }, after);
            }
        }
    }

    /// `defer p(args);` [5.1].
    ///
    /// "When the `defer` statement executes, the call is recorded. Arguments that are not
    /// variables are evaluated then, into temporaries. Arguments that are variables are
    /// bound by reference, as in any call" — which is exactly what argument lowering
    /// already does, so a record is the ordinary argument list plus a name. It is a
    /// closed list of places, not a closure [1].
    fn defer_stmt(&mut self, s: &Stmt, call: &Call) {
        self.charge(steps::Event::Statement);
        let Some((module, name, args)) = self.callee_and_args(call) else {
            return;
        };
        let record = self.defers;
        self.defers += 1;
        let site = self.site(s.span);
        self.push(ir::Instr::DeferRec {
            record,
            module,
            name,
            args,
            site,
        });
    }

    /// An exception's module-qualified name, as the report prints it (`ir.md` §6.1).
    ///
    /// An unqualified name is this module's if this module declares it, and a predefined
    /// one otherwise — predefined exceptions "need no declaration" [7.5] and are written
    /// with no module. A module's own declaration wins, because [4.1] gives a module's
    /// names priority over the library's.
    fn exception_name(&self, q: &crate::ast::QIdent) -> (String, String) {
        let name = q.name.text.clone();
        if let Some(m) = &q.module {
            return (self.emitted_module(&m.text), name);
        }
        if self
            .low
            .declared_exceptions
            .contains(&(self.source.clone(), name.clone()))
        {
            // "Different arguments give different instances, with different types and
            // exceptions" [4.4]: the exception belongs to the copy being emitted.
            return (self.emitted_self(), name);
        }
        (String::new(), name)
    }
}
