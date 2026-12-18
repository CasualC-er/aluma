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
            let args = fit(inst, want, &mut scopes, types, sigs, &m.name, diags);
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

fn fit(
    inst: &Instance,
    want: &[GenericParam],
    scopes: &mut Scopes,
    types: &Types,
    sigs: &crate::sig::Signatures,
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
                let home = q.module.as_ref().map_or(module, |m| m.text.as_str());
                let Some(sig) = sigs.get(home, &q.name.text) else {
                    out.push(Argument::Unknown(i));
                    continue;
                };
                let got: Vec<Option<TypeId>> = sig
                    .params
                    .iter()
                    .map(|p| match p {
                        crate::sig::Param::Value(t) => *t,
                        crate::sig::Param::Proc { .. } => None,
                    })
                    .collect();
                let expect: Vec<Option<TypeId>> = want_params
                    .iter()
                    .map(|p| match &p.ty {
                        ParamType::Value(t) => scopes.declared.resolve(t),
                        ParamType::Proc { .. } => None,
                    })
                    .collect();
                let result = want_result
                    .as_ref()
                    .and_then(|t| scopes.declared.resolve(t));
                let matches = got.len() == expect.len()
                    && got
                        .iter()
                        .zip(&expect)
                        .all(|(g, e)| same(types, *g, *e, &substitution))
                    && sig.has_result == want_result.is_some()
                    && same(types, sig.result, result, &substitution);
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
fn same(
    types: &Types,
    got: Option<TypeId>,
    want: Option<TypeId>,
    substitution: &BTreeMap<String, TypeId>,
) -> bool {
    // Only the *given* side may be unknown: that has been reported already. An unknown
    // declared type would make every argument fit, which is how a wrong procedure got
    // through before.
    let Some(want) = want else { return true };
    let Some(got) = got else { return true };
    if got == want {
        return true;
    }
    // A `T` in the declared signature stands for the given type.
    if let TypeKind::Parameter { name, .. } = types.kind(types.underlying(want))
        && let Some(given) = substitution.get(name)
    {
        return types.underlying(got) == types.underlying(*given);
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

/// Walk the instantiation chain from `module`, reporting one that nests deeper than
/// `MAX_DEPTH` and naming the chain [4.4].
fn depth(
    module: &str,
    params: &BTreeMap<&str, &Vec<GenericParam>>,
    loaded: &Loaded,
    diags: &mut Diagnostics,
) {
    let mut chain: Vec<String> = vec![module.to_owned()];
    let mut seen: BTreeSet<String> = BTreeSet::new();
    seen.insert(module.to_owned());
    let mut at = module.to_owned();
    loop {
        let Some(m) = loaded.modules.iter().find(|x| x.name == at) else {
            return;
        };
        let Some(program) = &m.program else { return };
        let next = program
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
            .find_map(|item| {
                let i = item.instance.as_ref()?;
                params
                    .contains_key(i.generic.text.as_str())
                    .then(|| (i.generic.text.clone(), item.span))
            });
        let Some((generic, span)) = next else { return };
        // A cycle in instantiation is an import cycle, which the loader reports [4.1].
        if !seen.insert(generic.clone()) {
            return;
        }
        chain.push(generic.clone());
        if chain.len() > MAX_DEPTH {
            diags.error(
                span,
                format!(
                    "generic instantiations nest more than {MAX_DEPTH} deep [4.4]: {}",
                    chain.join(" -> ")
                ),
            );
            return;
        }
        at = generic;
    }
}
