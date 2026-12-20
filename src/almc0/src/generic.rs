//! Generic instances: argument fitting, interning, and the nesting limit [4.4].
//!
//! Name resolution has already checked that an instance names a generic module, that the
//! argument count matches the `generic` lines, and that each argument's *name* exists as
//! the kind its parameter asks for. What is left needs types, so it is here: whether a
//! constant argument fits its declared type, whether a procedure argument matches the
//! declared signature once the type parameters are replaced, which instances are the same
//! instance, and how deep the instantiations nest.

use std::collections::{BTreeMap, BTreeSet};

use alm_core::Span;
use alm_core::diag::{Diagnostic, Diagnostics};

use crate::ast::{DeclKind, GenericArg, GenericParam, Instance, ParamType};
use crate::load::Loaded;
use crate::types::{Lookup, TypeId, TypeKind, Types};

/// "Instantiations can nest at most 32 deep" [4.4].
pub const MAX_DEPTH: usize = 32;

/// One argument of an instance, in the form that decides instance identity: "Two
/// arguments are the same when they are the same type, constants of equal value, or the
/// same procedure declaration" [4.4].
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Argument {
    Type(TypeId),
    Const(String),
    /// The procedure's module and name — its *declaration*, not its signature, so two
    /// procedures with the same shape stay different arguments.
    Proc(String, String),
    /// Something already reported. Never equal to anything, so one bad argument does not
    /// make two instances look alike.
    Unknown(usize),
}

/// The instances of the program, one entry per distinct (generic module, arguments)
/// [4.4]: "The same generic module with the same arguments is one instance, wherever it
/// is imported. The import name is only a local name for it."
#[derive(Default, Debug)]
pub struct Instances {
    interned: BTreeMap<(String, Vec<Argument>), usize>,
    /// Where each instance was first written, for a diagnostic.
    first: Vec<Span>,
}

impl Instances {
    /// The instance number for these arguments, interning on first sight.
    pub fn intern(&mut self, generic: &str, args: Vec<Argument>, at: Span) -> usize {
        let key = (generic.to_owned(), args);
        if let Some(n) = self.interned.get(&key) {
            return *n;
        }
        let n = self.first.len();
        self.first.push(at);
        self.interned.insert(key, n);
        n
    }

    pub fn len(&self) -> usize {
        self.first.len()
    }

    pub fn is_empty(&self) -> bool {
        self.first.is_empty()
    }
}

/// Check every instance in the program.
pub fn check(
    loaded: &Loaded,
    types: &Types,
    consts: &crate::consts::Consts,
    sigs: &crate::sig::Signatures,
    diags: &mut Diagnostics,
) -> Instances {
    let mut out = Instances::default();
    // Which modules are generic, and what their parameters are.
    let mut params: BTreeMap<&str, &Vec<GenericParam>> = BTreeMap::new();
    for m in &loaded.modules {
        if let Some(p) = &m.program
            && !p.generics.is_empty()
        {
            params.insert(&m.name, &p.generics);
        }
    }
    // Instance aliases, per module: `import Inst is Gen(int);` makes `Inst::f` name
    // `Gen::f`, because "the import name is only a local name for it" [4.4]. Name
    // resolution redirects these in `resolve::qualified`; the signature table is keyed by
    // the *generic* module, so a procedure argument written `Gen2(Inst::f)` has to be
    // redirected here too. It was not, and the lookup silently produced
    // `Argument::Unknown`, which skips the signature check — so a procedure of the wrong
    // shape was accepted.
    let mut aliases: BTreeMap<(&str, &str), &Instance> = BTreeMap::new();
    for m in &loaded.modules {
        let Some(program) = &m.program else { continue };
        let items = program.imports.iter().flat_map(|l| &l.items).chain(
            program
                .decls
                .iter()
                .filter_map(|d| match &d.kind {
                    DeclKind::Instance(l) => Some(l),
                    _ => None,
                })
                .flat_map(|l| &l.items),
        );
        for item in items {
            if let Some(inst) = &item.instance {
                aliases.insert((m.name.as_str(), item.name.text.as_str()), inst);
            }
        }
    }
    for m in &loaded.modules {
        let Some(program) = &m.program else { continue };
        // "A generic module cannot be the main module and cannot declare `start`" [4.4].
        if !program.generics.is_empty() {
            if loaded
                .modules
                .get(loaded.main)
                .is_some_and(|x| x.name == m.name)
            {
                let at = match &program.generics[0] {
                    GenericParam::Type { span, .. }
                    | GenericParam::Const { span, .. }
                    | GenericParam::Proc { span, .. } => *span,
                };
                diags.error(
                    at,
                    "a generic module cannot be the main module [4.4]".to_owned(),
                );
            }
            for decl in &program.decls {
                if let DeclKind::Proc { name, .. } = &decl.kind
                    && name.text == "start"
                {
                    diags.error(
                        name.span,
                        "a generic module cannot declare `start` [4.4]".to_owned(),
                    );
                }
            }
        }
        let mut instances: Vec<&Instance> = Vec::new();
        let mut spans: Vec<Span> = Vec::new();
        for line in &program.imports {
            for item in &line.items {
                if let Some(i) = &item.instance {
                    instances.push(i);
                    spans.push(item.span);
                }
            }
        }
        for decl in &program.decls {
            if let DeclKind::Instance(line) = &decl.kind {
                for item in &line.items {
                    if let Some(i) = &item.instance {
                        instances.push(i);
                        spans.push(item.span);
                    }
                }
            }
        }
        for (inst, at) in instances.iter().zip(&spans) {
            let Some(want) = params.get(inst.generic.text.as_str()) else {
                continue;
            };
            let mut lookup = Lookup {
                module: &m.name,
                types,
                consts,
            };
            // The *declared* signature's types belong to the generic module: its `A` is
            // not a name in the module doing the importing, and resolving it there gave
            // `None`, which matched anything and let a wrong procedure through.
            let mut declared = Lookup {
                module: &inst.generic.text,
                types,
                consts,
            };
            let mut scopes = Scopes {
                given: &mut lookup,
                declared: &mut declared,
            };
            let args = fit(
                inst,
                want,
                &mut scopes,
                types,
                sigs,
                &aliases,
                &params,
                consts,
                &m.name,
                diags,
            );
            out.intern(&inst.generic.text, args, *at);
        }
        // "Instantiations can nest at most 32 deep. A chain that goes deeper is a compile
        // error that names the chain" [4.4].
        depth(&m.name, &params, loaded, diags);
    }
    out
}

/// Fit each argument to its parameter, returning the arguments in identity form.
struct Scopes<'a, 'b> {
    /// Where the *given* arguments are written: the importing module.
    given: &'a mut Lookup<'b>,
    /// Where the *declared* signature is written: the generic module. Its `A` is not a
    /// name in the importing module, and resolving it there made every argument fit.
    declared: &'a mut Lookup<'b>,
}

#[allow(clippy::too_many_arguments)]
fn fit(
    inst: &Instance,
    want: &[GenericParam],
    scopes: &mut Scopes,
    types: &Types,
    sigs: &crate::sig::Signatures,
    aliases: &BTreeMap<(&str, &str), &Instance>,
    generics: &BTreeMap<&str, &Vec<GenericParam>>,
    consts: &crate::consts::Consts,
    module: &str,
    diags: &mut Diagnostics,
) -> Vec<Argument> {
    let lookup = &mut *scopes.given;
    // The type parameters, in order, so a procedure signature can be compared with the
    // type parameters replaced by the given types [4.4].
    let mut substitution: BTreeMap<String, TypeId> = BTreeMap::new();
    for (p, a) in want.iter().zip(&inst.args) {
        if let (GenericParam::Type { name, .. }, GenericArg::Type(t)) = (p, a)
            && let Some(id) = lookup.resolve(t)
        {
            substitution.insert(name.text.clone(), id);
        }
    }
    let mut out = Vec::with_capacity(inst.args.len());
    for (i, (p, a)) in want.iter().zip(&inst.args).enumerate() {
        out.push(match p {
            GenericParam::Type { .. } => match a {
                GenericArg::Type(t) => match lookup.resolve(t) {
                    Some(id) => Argument::Type(id),
                    None => Argument::Unknown(i),
                },
                GenericArg::Expr(_) => Argument::Unknown(i),
            },
            GenericParam::Const { ty, span, .. } => {
                let GenericArg::Expr(e) = a else {
                    out.push(Argument::Unknown(i));
                    continue;
                };
                let mut quiet = Diagnostics::new();
                match crate::consts::evaluate_expr(module, lookup.consts, e, &mut quiet) {
                    Some(v) => {
                        // "a constant `int`" and the like: the declared type decides.
                        if let Some(id) = lookup.resolve(ty)
                            && !constant_fits(types, id, &v)
                        {
                            diags.push(
                                Diagnostic::error(
                                    e.span,
                                    format!(
                                        "this constant does not fit the generic \
                                         parameter's type {} [4.4]",
                                        types.describe(id)
                                    ),
                                )
                                .note(*span, "declared here".to_owned()),
                            );
                        }
                        Argument::Const(format!("{v:?}"))
                    }
                    None => {
                        diags.error(
                            e.span,
                            "a `generic const` takes a constant expression [4.4]".to_owned(),
                        );
                        Argument::Unknown(i)
                    }
                }
            }
            GenericParam::Proc {
                params: want_params,
                result: want_result,
                span,
                ..
            } => {
                let Some(q) = argument_name(a) else {
                    diags.error(
                        argument_span(a),
                        "a `generic proc` takes the name of a procedure [4.4]".to_owned(),
                    );
                    out.push(Argument::Unknown(i));
                    continue;
                };
                // "The built-in procedures that accept several types (9) cannot be given
                // as arguments" [4.4].
                if q.module.is_none()
                    && crate::library::lookup(&q.name.text).is_some_and(|l| l.builtin)
                {
                    diags.error(
                        q.name.span,
                        format!(
                            "`{}` is a built-in that accepts several types, and those \
                             cannot be given as generic arguments [4.4]",
                            q.name.text
                        ),
                    );
                    out.push(Argument::Unknown(i));
                    continue;
                }
                // A qualifier may be an instance alias, which names the generic module
                // the signature table is keyed by [4.4]. Two substitutions are then in
                // play and both must be applied: the *aliased* module's own parameters
                // (`Inst is Holder(int)` makes Holder's `T` an `int` in the signature
                // read from the table) and the `generic proc` line's (`A` := the type
                // given to *this* instance). Applying only the second rejected a correct
                // argument; applying neither — which is what the alias produced before,
                // by failing the lookup and falling to `Argument::Unknown` — accepted
                // every argument.
                let written = q.module.as_ref().map_or(module, |m| m.text.as_str());
                let alias = aliases.get(&(module, written)).copied();
                let home = alias.map_or(written, |i| i.generic.text.as_str());
                let instance_subst = match alias {
                    Some(i) => instance_substitution(i, generics, types, consts, lookup, module),
                    None => BTreeMap::new(),
                };
                let Some(sig) = sigs.get(home, &q.name.text) else {
                    out.push(Argument::Unknown(i));
                    continue;
                };
                let got: Vec<Position> = sig
                    .params
                    .iter()
                    .map(|p| match p {
                        crate::sig::Param::Value(t) => {
                            Position::Value(t.map(|id| *instance_subst.get(&id).unwrap_or(&id)))
                        }
                        crate::sig::Param::Proc { .. } => Position::Proc,
                    })
                    .collect();
                let expect: Vec<Position> = want_params
                    .iter()
                    .map(|p| match &p.ty {
                        ParamType::Value(t) => Position::Value(scopes.declared.resolve(t)),
                        ParamType::Proc { .. } => Position::Proc,
                    })
                    .collect();
                let result = want_result
                    .as_ref()
                    .and_then(|t| scopes.declared.resolve(t));
                let matches = got.len() == expect.len()
                    && got
                        .iter()
                        .zip(&expect)
                        .all(|(g, e)| same(types, g, e, &substitution))
                    && sig.has_result == want_result.is_some()
                    && same(
                        types,
                        &Position::Value(
                            sig.result.map(|id| *instance_subst.get(&id).unwrap_or(&id)),
                        ),
                        &Position::Value(result),
                        &substitution,
                    );
                if !matches {
                    diags.push(
                        Diagnostic::error(
                            q.name.span,
                            format!(
                                "`{}` does not have the declared signature: a procedure \
                                 argument must have exactly the parameter and result \
                                 types of the `generic proc` line, with the type \
                                 parameters replaced by the given types [4.4]",
                                q.name.text
                            ),
                        )
                        .note(*span, "declared here".to_owned()),
                    );
                }
                Argument::Proc(home.to_owned(), q.name.text.clone())
            }
        });
    }
    out
}

/// Does the constant fit the parameter's declared type? Only the coarse question —
/// whether it is the right sort of value — since a `generic const` is "a constant `int`"
/// or another number type, and the range checks are the ordinary assignment ones.
fn constant_fits(types: &Types, id: TypeId, v: &crate::consts::ConstValue) -> bool {
    use crate::consts::ConstValue as C;
    matches!(
        (types.kind(types.underlying(id)), v),
        (TypeKind::Int | TypeKind::Byte, C::Int(_))
            | (TypeKind::Fixed { .. }, C::Int(_) | C::Fixed { .. })
            | (TypeKind::Bool, C::Bool(_))
            | (TypeKind::Char, C::Char(_))
            | (TypeKind::Error, _)
    )
}

/// Structural equality with the type parameters replaced [4.4]. `None` on either side is
/// an unresolved type, already reported, and matches anything.
/// The substitution an instance alias carries: the aliased generic module's own type
/// parameters, as type ids in *that* module's scope, mapped to the types the instance
/// gives them.
///
/// Resolved in two scopes on purpose. A parameter name (`T`) is a name of the generic
/// module, so it resolves there; the argument (`int`, or a type of the importer) is
/// written at the import, so it resolves in the importing module. Resolving either in
/// the other's scope is the mistake that made a wrong procedure fit once already.
fn instance_substitution(
    inst: &Instance,
    generics: &BTreeMap<&str, &Vec<GenericParam>>,
    types: &Types,
    consts: &crate::consts::Consts,
    given: &mut Lookup<'_>,
    _module: &str,
) -> BTreeMap<TypeId, TypeId> {
    let mut out = BTreeMap::new();
    let Some(params) = generics.get(inst.generic.text.as_str()) else {
        return out;
    };
    let mut home = Lookup {
        module: inst.generic.text.as_str(),
        types,
        consts,
    };
    for (p, a) in params.iter().zip(&inst.args) {
        let GenericParam::Type { name, .. } = p else {
            continue;
        };
        let GenericArg::Type(t) = a else { continue };
        let Some(from) = home.named(&crate::ast::QIdent {
            module: None,
            name: name.clone(),
            span: name.span,
        }) else {
            continue;
        };
        if let Some(to) = given.resolve(t) {
            out.insert(from, to);
        }
    }
    out
}

/// One parameter or result position of a signature being matched.
///
/// A procedure parameter is second-class [7.2] and has no `TypeId` a variable could
/// have, so it is its own case rather than an absent type. Collapsing the two into
/// `Option<TypeId>` is what hid the hole below: `None` meant both "a procedure
/// parameter" and "a type that did not resolve", and the only safe reading of a `None`
/// that might be a procedure parameter is "matches".
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Position {
    /// A value parameter, with its type — `None` if the type did not resolve.
    Value(Option<TypeId>),
    /// A procedure parameter.
    Proc,
}

fn same(
    types: &Types,
    got: &Position,
    want: &Position,
    substitution: &BTreeMap<String, TypeId>,
) -> bool {
    let (got, want) = match (got, want) {
        // Matching their parameter lists in turn is [4.4] work still to do; what matters
        // here is that a procedure parameter and a value parameter never match.
        (Position::Proc, Position::Proc) => return true,
        (Position::Proc, _) | (_, Position::Proc) => return false,
        (Position::Value(g), Position::Value(w)) => (g, w),
    };
    // Only the *given* side may be unknown: that has been reported already. An unknown
    // declared type would make every argument fit, which is how a wrong procedure got
    // through before — and which this very function still did, because it tested `want`
    // first and short-circuited on it. The declared side now yields no match at all.
    let Some(want) = want else { return false };
    let Some(got) = got else { return true };
    if got == want {
        return true;
    }
    // A `T` in the declared signature stands for the given type.
    if let TypeKind::Parameter { name, .. } = types.kind(types.underlying(*want))
        && let Some(given) = substitution.get(name)
    {
        return types.underlying(*got) == types.underlying(*given);
    }
    false
}

fn argument_name(a: &GenericArg) -> Option<&crate::ast::QIdent> {
    match a {
        GenericArg::Type(t) => match &t.kind {
            crate::ast::TypeKind::Named(q) => Some(q),
            _ => None,
        },
        GenericArg::Expr(e) => match &e.kind {
            crate::ast::ExprKind::Designator(d) if d.selectors.is_empty() => Some(&d.base),
            _ => None,
        },
    }
}

fn argument_span(a: &GenericArg) -> Span {
    match a {
        GenericArg::Type(t) => t.span,
        GenericArg::Expr(e) => e.span,
    }
}

/// Report any instantiation chain that nests deeper than `MAX_DEPTH`, naming it [4.4].
///
/// Every branch is measured, not just the first. The walk used to take the first generic
/// instance it found per module (`find_map`) and follow a single chain, so a module that
/// imports two generic modules had only one of them counted.
///
/// The instance graph is a DAG — a cycle in it is an import cycle, which the loader
/// reports [4.1] — so the deepest chain below each module is memoized and the whole
/// thing is linear. Searching every path without the memo would be exponential in a
/// diamond.
struct Depth<'a> {
    params: &'a BTreeMap<&'a str, &'a Vec<GenericParam>>,
    loaded: &'a Loaded,
    /// module -> (length of the deepest chain below it, the next module on that chain
    /// and the span of the import that reaches it).
    memo: BTreeMap<String, (usize, Option<(String, Span)>)>,
    /// Modules on the current path, so a cycle the loader has already reported does not
    /// make this recurse forever.
    on_path: BTreeSet<String>,
}

impl Depth<'_> {
    /// The generic instances a module imports, in source order: `import` lines first,
    /// then instance imports standing among the declarations [4.4].
    fn successors(&self, module: &str) -> Vec<(String, Span)> {
        let Some(m) = self.loaded.modules.iter().find(|x| x.name == module) else {
            return Vec::new();
        };
        let Some(program) = &m.program else {
            return Vec::new();
        };
        program
            .imports
            .iter()
            .flat_map(|l| &l.items)
            .chain(
                program
                    .decls
                    .iter()
                    .filter_map(|d| match &d.kind {
                        DeclKind::Instance(l) => Some(l),
                        _ => None,
                    })
                    .flat_map(|l| &l.items),
            )
            .filter_map(|item| {
                let i = item.instance.as_ref()?;
                self.params
                    .contains_key(i.generic.text.as_str())
                    .then(|| (i.generic.text.clone(), item.span))
            })
            .collect()
    }

    /// The length of the deepest chain starting at `module`, counting `module` itself.
    fn deepest(&mut self, module: &str) -> usize {
        if let Some((d, _)) = self.memo.get(module) {
            return *d;
        }
        if !self.on_path.insert(module.to_owned()) {
            // A cycle: the loader reports it [4.1], and stopping here keeps this walk
            // from following it.
            return 1;
        }
        let mut best = 1;
        let mut via = None;
        for (next, span) in self.successors(module) {
            let d = 1 + self.deepest(&next);
            if d > best {
                best = d;
                via = Some((next, span));
            }
        }
        self.on_path.remove(module);
        self.memo.insert(module.to_owned(), (best, via.clone()));
        best
    }

    /// The deepest chain from `module`, as module names.
    fn chain(&mut self, module: &str) -> (Vec<String>, Option<Span>) {
        let mut names = vec![module.to_owned()];
        let mut at = module.to_owned();
        let mut last = None;
        // Bounded by the memo, which holds one entry per module.
        while let Some((_, Some((next, span)))) = self.memo.get(&at).cloned() {
            names.push(next.clone());
            last = Some(span);
            at = next;
            if names.len() > MAX_DEPTH + 1 {
                break;
            }
        }
        (names, last)
    }
}

fn depth(
    module: &str,
    params: &BTreeMap<&str, &Vec<GenericParam>>,
    loaded: &Loaded,
    diags: &mut Diagnostics,
) {
    let mut d = Depth {
        params,
        loaded,
        memo: BTreeMap::new(),
        on_path: BTreeSet::new(),
    };
    if d.deepest(module) <= MAX_DEPTH {
        return;
    }
    let (chain, at) = d.chain(module);
    let Some(span) = at else { return };
    diags.error(
        span,
        format!(
            "generic instantiations nest more than {MAX_DEPTH} deep [4.4]: {}",
            chain.join(" -> ")
        ),
    );
}
