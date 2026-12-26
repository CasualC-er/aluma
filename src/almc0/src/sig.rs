//! The signature table: what every user procedure takes and gives [7.2].
//!
//! Built before any body is checked, because a call may precede the declaration it names
//! — within a module declaration-before-use applies to *names* [4.3], but a call across
//! modules has no such order, and a `proc` in an `also` group may be called by the
//! procedure declared before it.
//!
//! Library procedures are not here: they are polymorphic in ways no table expresses
//! (`len` over every array, `min` over every number type), so `check::call` handles them
//! by name [4.1]. A module that declares its own procedure of a library name hides it,
//! and then this table is what the call resolves against.

use std::collections::BTreeMap;

use alm_core::Span;

use crate::ast::{DeclKind, ParamType};
use crate::load::Loaded;
use crate::types::{Lookup, TypeId, Types};

/// One parameter of a user procedure.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Param {
    /// An ordinary by-reference parameter [7.2]. `None` when its type did not resolve,
    /// which has been reported already and must not be reported again at every call.
    Value(Option<TypeId>),
    /// A procedure parameter: `less: proc(int, int): bool` [7.2]. Second-class, so the
    /// argument is the *name* of a procedure whose signature matches exactly.
    Proc {
        params: Vec<Option<TypeId>>,
        result: Option<TypeId>,
        /// `true` when the written signature had a result at all, so that "no result"
        /// and "a result this checker could not resolve" stay apart.
        has_result: bool,
    },
}

/// What one procedure takes and gives.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Sig {
    pub params: Vec<Param>,
    /// `None` for a procedure with no result, which [7.2] makes a statement-only call.
    pub result: Option<TypeId>,
    pub has_result: bool,
    /// Where it was declared, for the "declared here" note.
    pub span: Span,
    /// The names of the parameters, for a diagnostic that can say which one is wrong.
    pub names: Vec<String>,
}

impl Sig {
    /// The arity a call must match. Every parameter is required: there are no defaults
    /// and no variadic procedures.
    pub fn arity(&self) -> usize {
        self.params.len()
    }
}

/// Every user procedure in the program, by module and name, and the declared type of
/// every `share` value.
#[derive(Default, Debug)]
pub struct Signatures {
    by_name: BTreeMap<(String, String), Sig>,
    /// `share` values: their declared type, and where they were declared [4.2].
    shares: BTreeMap<(String, String), (Option<TypeId>, Span)>,
}

impl Signatures {
    pub fn get(&self, module: &str, name: &str) -> Option<&Sig> {
        self.by_name.get(&(module.to_owned(), name.to_owned()))
    }

    /// The declared type of a `share`. `Some(None)` means it was declared but its type
    /// did not resolve, which has been reported already.
    pub fn share(&self, module: &str, name: &str) -> Option<Option<TypeId>> {
        self.shares
            .get(&(module.to_owned(), name.to_owned()))
            .map(|(id, _)| *id)
    }

    pub fn len(&self) -> usize {
        self.by_name.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_name.is_empty()
    }
}

/// Collect the signatures of every procedure in every module.
///
/// A type that does not resolve becomes `None` rather than an error: whatever made it
/// unresolvable has already been reported by name resolution or by the type graph, and a
/// second message about the same type would be noise. `None` then matches anything, so
/// one bad declaration does not produce an error at every call of the procedure.
pub fn collect(loaded: &Loaded, types: &Types, consts: &crate::consts::Consts) -> Signatures {
    let mut out = Signatures::default();
    for m in &loaded.modules {
        let Some(program) = &m.program else { continue };
        let mut lookup = Lookup {
            module: &m.name,
            types,
            consts,
        };
        for decl in &program.decls {
            // "`share ident : type is expr ;`" [4.2]: a declared type, read here for the
            // same reason a parameter's is — a reference to it may precede it in another
            // module, and the checker needs the type to check fields, elements and
            // arithmetic on it. Before this, a `share` read typed as `Unknown` and every
            // such use went unchecked.
            if let DeclKind::Share { name, ty, .. } = &decl.kind {
                out.shares.insert(
                    (m.name.clone(), name.text.clone()),
                    (lookup.resolve(ty), name.span),
                );
                continue;
            }
            let DeclKind::Proc {
                name,
                params,
                result,
                ..
            } = &decl.kind
            else {
                continue;
            };
            let mut ps = Vec::with_capacity(params.len());
            let mut names = Vec::with_capacity(params.len());
            for p in params {
                names.push(p.name.text.clone());
                ps.push(match &p.ty {
                    ParamType::Value(t) => Param::Value(lookup.resolve(t)),
                    ParamType::Proc {
                        params: inner,
                        result,
                        ..
                    } => Param::Proc {
                        params: inner.iter().map(|t| lookup.resolve(t)).collect(),
                        result: result.as_ref().and_then(|t| lookup.resolve(t)),
                        has_result: result.is_some(),
                    },
                });
            }
            out.by_name.insert(
                (m.name.clone(), name.text.clone()),
                Sig {
                    params: ps,
                    result: result.as_ref().and_then(|t| lookup.resolve(t)),
                    has_result: result.is_some(),
                    span: name.span,
                    names,
                },
            );
        }
    }
    generic_parameters(&mut out, loaded, types, consts);
    instances(&mut out, types);
    in_runtime(&mut out, types, loaded);
    out
}

/// The `generic proc` lines of every generic module [4.4].
///
/// "A procedure parameter is called like any procedure and can be passed to other
/// procedures", so inside the module it is a name with a signature, and the one table
/// that answers "what does this call take?" is this one. Registering it here is also what
/// makes the call *checked*: before this a call to one resolved to no signature at all
/// and every argument went unchecked.
fn generic_parameters(
    out: &mut Signatures,
    loaded: &Loaded,
    types: &Types,
    consts: &crate::consts::Consts,
) {
    for m in &loaded.modules {
        let Some(program) = &m.program else { continue };
        let mut lookup = Lookup {
            module: &m.name,
            types,
            consts,
        };
        for param in &program.generics {
            let crate::ast::GenericParam::Proc {
                name,
                params,
                result,
                span,
            } = param
            else {
                continue;
            };
            out.by_name.insert(
                (m.name.clone(), name.text.clone()),
                Sig {
                    params: params
                        .iter()
                        .map(|p| match &p.ty {
                            ParamType::Value(t) => Param::Value(lookup.resolve(t)),
                            ParamType::Proc {
                                params: inner,
                                result,
                                ..
                            } => Param::Proc {
                                params: inner.iter().map(|t| lookup.resolve(t)).collect(),
                                result: result.as_ref().and_then(|t| lookup.resolve(t)),
                                has_result: result.is_some(),
                            },
                        })
                        .collect(),
                    result: result.as_ref().and_then(|t| lookup.resolve(t)),
                    has_result: result.is_some(),
                    span: *span,
                    names: params.iter().map(|p| p.name.text.clone()).collect(),
                },
            );
        }
    }
}

/// A `share`'s table entry: `((module, name), (declared type, where))`.
type ShareEntry = ((String, String), (Option<TypeId>, Span));

/// One copy of a generic module's signatures per instance, with the arguments put in.
///
/// "The types, exceptions, shared values and procedures of an instance exist once per
/// instance" [4.4]: `Numbers::push` and `Letters::push` are two procedures, and they take
/// different types. The generic module is checked once with its parameters opaque, so the
/// table it builds is the pattern these are stamped from.
fn instances(out: &mut Signatures, types: &Types) {
    let mut put: Vec<((String, String), Sig)> = Vec::new();
    let mut shares: Vec<ShareEntry> = Vec::new();
    for n in 0..types.instances.len() {
        let Some(entry) = types.instances.get(n) else {
            continue;
        };
        let module = types.instances.module_name(n);
        let subst = |id: Option<TypeId>| id.map(|t| types.substituted(n, t).unwrap_or(t));
        for ((home, name), sig) in out.by_name.iter() {
            if *home != entry.generic {
                continue;
            }
            put.push((
                (module.clone(), name.clone()),
                Sig {
                    params: sig
                        .params
                        .iter()
                        .map(|p| match p {
                            Param::Value(t) => Param::Value(subst(*t)),
                            Param::Proc {
                                params,
                                result,
                                has_result,
                            } => Param::Proc {
                                params: params.iter().map(|t| subst(*t)).collect(),
                                result: subst(*result),
                                has_result: *has_result,
                            },
                        })
                        .collect(),
                    result: subst(sig.result),
                    has_result: sig.has_result,
                    span: sig.span,
                    names: sig.names.clone(),
                },
            ));
        }
        for ((home, name), (ty, at)) in out.shares.iter() {
            if *home != entry.generic {
                continue;
            }
            shares.push(((module.clone(), name.clone()), (subst(*ty), *at)));
        }
    }
    out.by_name.extend(put);
    out.shares.extend(shares);
}

/// The signatures of the `std` procedures `almrt` implements (`abi.md` §12).
///
/// They are ordinary procedures of a module named `std` [4.1], so they belong in the
/// same table as any other: a call to one is then checked for arity and argument types
/// like any call, and lowered as an ordinary `Call`. Before this they were in no table
/// at all, so `writeLine(1, 2, 3)` was accepted in silence.
///
/// Parameter *names* are given because a diagnostic says which argument is wrong, and
/// the span is the main module's first declaration: nothing in the program declared
/// these, and a "declared here" note pointing into `std` has nowhere to point.
fn in_runtime(out: &mut Signatures, types: &Types, loaded: &Loaded) {
    let Some(string) = types.interned_ref_array_of_char() else {
        return;
    };
    let at = loaded
        .modules
        .get(loaded.main)
        .and_then(|m| m.program.as_ref())
        .and_then(|p| p.decls.first())
        .map_or_else(|| Span::new(alm_core::diag::SourceId(0), 0, 0), |d| d.span);
    let text = |name: &'static str| {
        (
            name,
            Sig {
                params: vec![Param::Value(Some(string))],
                result: None,
                has_result: false,
                span: at,
                names: vec!["text".to_owned()],
            },
        )
    };
    // The primitives are interned first and their ids are stable (`types::build`), so a
    // lookup here cannot fail for a well-formed type graph; a `None` means the graph was
    // not built, and then there is nothing to register against.
    let (Some(int), Some(ch), Some(bool_), Some(byte), Some(file)) = (
        types.interned("int"),
        types.interned("char"),
        types.interned("bool"),
        types.interned("byte"),
        types.interned("File"),
    ) else {
        return;
    };
    // [9.3]'s own types: `ref array of byte` for the byte operations and `ref array of
    // String` for `list`. Both are interned by `types::build` whether or not the program
    // writes them, for the reason `String` is.
    let (Some(bytes), Some(strings)) = (
        types.reference_to(byte, true),
        types.reference_to(string, true),
    ) else {
        return;
    };
    let one = |name: &'static str, param: TypeId, pname: &'static str, result: Option<TypeId>| {
        (
            name,
            Sig {
                params: vec![Param::Value(Some(param))],
                result,
                has_result: result.is_some(),
                span: at,
                names: vec![pname.to_owned()],
            },
        )
    };
    let two = |name: &'static str, param: TypeId, result: Option<TypeId>| {
        (
            name,
            Sig {
                params: vec![Param::Value(Some(param)), Param::Value(Some(param))],
                result,
                has_result: result.is_some(),
                span: at,
                names: vec!["a".to_owned(), "b".to_owned()],
            },
        )
    };
    // [9.3]'s `write(f, s)` and `writeLine(f, s)`. One signature, not two: "`write(s)`
    // means `write(stdout(), s)`", so the short form is the compiler supplying the
    // stream and not a second procedure.
    let on_file = |name: &'static str| {
        (
            name,
            Sig {
                params: vec![Param::Value(Some(file)), Param::Value(Some(string))],
                result: None,
                has_result: false,
                span: at,
                names: vec!["f".to_owned(), "text".to_owned()],
            },
        )
    };
    // `stdin()`, `stdout()`, `stderr()`: no parameters, a `File` each.
    let stream = |name: &'static str| {
        (
            name,
            Sig {
                params: vec![],
                result: Some(file),
                has_result: true,
                span: at,
                names: vec![],
            },
        )
    };
    // The path operations, which "work on paths, not on open files" [9.3].
    let on_path = |name: &'static str, result: Option<TypeId>| {
        (
            name,
            Sig {
                params: vec![Param::Value(Some(string))],
                result,
                has_result: result.is_some(),
                span: at,
                names: vec!["path".to_owned()],
            },
        )
    };
    let ints = |name: &'static str| two(name, int, Some(int));
    for (name, sig) in [
        on_file("write"),
        on_file("writeLine"),
        text("writeErr"),
        text("writeErrLine"),
        // [9.2]: `readLine()` answers the next line "or `nil` at end of input", so its
        // result is a `String` and a `nil` test is how a program sees the end. [9.3]
        // gives it the `File` to read from, and `readLine()` "means `readLine(stdin())`".
        (
            "readLine",
            Sig {
                params: vec![Param::Value(Some(file))],
                result: Some(string),
                has_result: true,
                span: at,
                names: vec!["f".to_owned()],
            },
        ),
        // `open(path, mode)` [9.3]. The mode is an `int` here because that is what
        // reaches the runtime (abi §12): `ModeRead` and its two siblings are names the
        // compiler recognises at the call site, the way it recognises a rounding mode
        // [9.5], so no program ever writes an `int` in this position.
        (
            "open",
            Sig {
                params: vec![Param::Value(Some(string)), Param::Value(Some(int))],
                result: Some(file),
                has_result: true,
                span: at,
                names: vec!["path".to_owned(), "mode".to_owned()],
            },
        ),
        (
            "close",
            Sig {
                params: vec![Param::Value(Some(file))],
                result: None,
                has_result: false,
                span: at,
                names: vec!["f".to_owned()],
            },
        ),
        stream("stdin"),
        stream("stdout"),
        stream("stderr"),
        // `readBytes(f, n)`: "up to `n` bytes as a `ref array of byte`, or `nil` at end
        // of file" [9.3].
        (
            "readBytes",
            Sig {
                params: vec![Param::Value(Some(file)), Param::Value(Some(int))],
                result: Some(bytes),
                has_result: true,
                span: at,
                names: vec!["f".to_owned(), "n".to_owned()],
            },
        ),
        (
            "writeBytes",
            Sig {
                params: vec![Param::Value(Some(file)), Param::Value(Some(bytes))],
                result: None,
                has_result: false,
                span: at,
                names: vec!["f".to_owned(), "a".to_owned()],
            },
        ),
        on_path("exists", Some(bool_)),
        on_path("delete", None),
        on_path("mkdir", None),
        on_path("list", Some(strings)),
        (
            "rename",
            Sig {
                params: vec![Param::Value(Some(string)), Param::Value(Some(string))],
                result: None,
                has_result: false,
                span: at,
                names: vec!["from".to_owned(), "to".to_owned()],
            },
        ),
        // [9.1]: "`args()` returns the command-line arguments as a `ref array of String`,
        // not including the program name."
        (
            "args",
            Sig {
                params: vec![],
                result: types.reference_to(string, true),
                has_result: true,
                span: at,
                names: vec![],
            },
        ),
        // [8.3]: "`sync()` stops the caller for the rest of the round. It stays runnable
        // and resumes in the next round."
        (
            "sync",
            Sig {
                params: vec![],
                result: None,
                has_result: false,
                span: at,
                names: vec![],
            },
        ),
        one("intStr", int, "n", Some(string)),
        one("charStr", ch, "c", Some(string)),
        one("strInt", string, "s", Some(int)),
        one("ord", ch, "c", Some(int)),
        one("chr", int, "n", Some(ch)),
        one("hashInt", int, "n", Some(int)),
        one("hashString", string, "s", Some(int)),
        // [9]: "raises `AssertFailed` if the `bool` `c` is false".
        one("assert", bool_, "c", None),
        // [9.5]'s bit and wrap operations, every one of them `int` to `int`.
        ints("band"),
        ints("bor"),
        ints("bxor"),
        one("bnot", int, "a", Some(int)),
        ints("shl"),
        ints("shr"),
        ints("rotl"),
        ints("rotr"),
        ints("wrapAdd"),
        ints("wrapSub"),
        ints("wrapMul"),
        ints("gcd"),
        // [9.6]'s time and randomness, all but `round`. `now()` is "the time as an `int`
        // of milliseconds"; `sleep(ms)` and `random(n)` take an `int` each. `round()` is
        // not here: it answers a `Round`, a `fixed(36, 0)`, and the checker types it the
        // way it types `version(v)` -- a `fixed` scale is not a `TypeId` this table can
        // name unless the program happens to have interned it.
        (
            "now",
            Sig {
                params: vec![],
                result: Some(int),
                has_result: true,
                span: at,
                names: vec![],
            },
        ),
        one("sleep", int, "ms", None),
        one("sleepRounds", int, "n", None),
        one("random", int, "n", Some(int)),
    ] {
        debug_assert!(
            alm_core::library::in_runtime(name).is_some(),
            "a signature for a name the runtime does not supply"
        );
        out.by_name
            .insert((alm_core::library::MODULE.to_owned(), name.to_owned()), sig);
    }
}
