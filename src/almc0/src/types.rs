//! The type graph [3.5, 4.3, 7.1, 7.4].
//!
//! Types are interned and compared by identity, because type compatibility is **by
//! name**: "two types are the same only if they are the same declared type (or both
//! spell out the same predefined type). Every `record` declaration is its own type"
//! [3.5]. So a declared type gets an id of its own and two spellings of the same
//! declaration share one; nothing here compares structures.
//!
//! A declared `type D is fixed(p, s);` or `type D is int;` is a **named number type**
//! whose name is a *tag* [7.4]: `price + fare` of different tags is a compile error even
//! though both are decimals. The tag is therefore part of the type's identity, which
//! falls out of name equivalence rather than needing a rule of its own.
//!
//! What this module computes:
//!
//! - an id per declared type, and per predefined or constructed type;
//! - the zero value of every type [3.3];
//! - whether `=` is defined on a type, which [7.1] makes a structural question: "records
//!   and arrays that contain no references, mailboxes, replies, views, publishers, tasks
//!   or files";
//! - the by-value containment cycles and alias loops that [4.3] forbids, reported with
//!   the cycle named.

use std::collections::BTreeMap;

use alm_core::diag::{Diagnostic, Diagnostics};
use alm_core::span::Span;

use crate::ast::{self, DeclKind};
use crate::consts::{ConstValue, Consts, evaluate_expr};
use crate::instance::{Argument, Instances};
use crate::load::Loaded;

/// An interned type.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct TypeId(pub u32);

/// What a type is.
///
/// A `Named` type is its own type whatever it is declared as, which is what name
/// equivalence means [3.5]. Its `underlying` says how it behaves.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum TypeKind {
    Int,
    Bool,
    Char,
    /// `byte`: 8-bit unsigned [7.3]. Mixes with `int` in arithmetic; the range check is
    /// on assignment.
    Byte,
    /// `fixed(p, s)`: at most `p` digits, `s` after the point [7.4].
    Fixed {
        precision: u32,
        scale: u32,
    },
    /// A declared type: `type D is T;`. Its own type, and a *tag* when `T` is a number
    /// type [7.4].
    Named {
        module: String,
        name: String,
        underlying: TypeId,
    },
    /// `record ... end`. Every declaration is its own type [3.5], so two records are
    /// the same type only through the same `Named`.
    Record {
        module: String,
        fields: Vec<Field>,
    },
    /// `array [n] of T`
    Array {
        length: u64,
        element: TypeId,
    },
    /// `ref R`, `ref array of T`: **owning** in a field, an element or a local, and a
    /// borrow as a parameter [7.6].
    Ref(TypeId),
    RefArray(TypeId),
    /// `tap R`, `tap array of T`: **non-owning** anywhere, storable and returnable, and
    /// stale once its owner releases the object [7.6].
    Tap(TypeId),
    TapArray(TypeId),
    Inbox(TypeId),
    Mailbox(TypeId),
    Reply(TypeId),
    View(TypeId),
    Publisher(TypeId),
    /// `task [of R]`
    Task(Option<TypeId>),
    /// A predefined opaque reference type: `File` [9.3]. `Listener` is `Net`'s [9.7].
    Opaque {
        name: String,
    },
    /// A generic module's type parameter [4.4]: opaque inside the module.
    Parameter {
        module: String,
        name: String,
    },
    /// Reported already; stops one mistake becoming many.
    Error,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Field {
    pub name: String,
    /// "A record field is visible unless its declaration starts with `private`" [4.1].
    pub private: bool,
    pub ty: TypeId,
    pub span: Span,
}

/// The zero value of a type [3.3].
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Zero {
    Int,
    Bool,
    Char,
    Fixed,
    /// A reference-like type: `ref`, `mailbox`, `reply`, `view`, `publisher`, `task`,
    /// `File` and `Listener` all start `nil` [3.3].
    Nil,
    /// "aggregates zero in every part" [3.3].
    Aggregate,
}

/// Every type in the program, interned.
#[derive(Clone, Debug, Default)]
pub struct Types {
    kinds: Vec<TypeKind>,
    /// Structural types that may be shared: the predefined ones and the constructed
    /// ones. A `Named` or `Record` is never interned by structure.
    interned: BTreeMap<String, TypeId>,
    /// `module::name` of every declared type.
    declared: BTreeMap<(String, String), TypeId>,
    /// The generic instances of the program [4.4]. An instance is a module of the
    /// compiled program that no file declares, so its declared types live in `declared`
    /// under the instance's own module name.
    pub instances: Instances,
    /// `(instance, a type of the generic module)` → the same type with that instance's
    /// arguments put in. Memoized because a record's fields and an argument's own
    /// instances walk the same types repeatedly, and because two walks that disagreed
    /// would break name equivalence [3.5].
    substituted: BTreeMap<(usize, TypeId), TypeId>,
}

impl Types {
    pub fn kind(&self, id: TypeId) -> &TypeKind {
        &self.kinds[id.0 as usize]
    }

    pub fn len(&self) -> usize {
        self.kinds.len()
    }

    pub fn is_empty(&self) -> bool {
        self.kinds.is_empty()
    }

    pub fn declared(&self, module: &str, name: &str) -> Option<TypeId> {
        self.declared
            .get(&(module.to_owned(), name.to_owned()))
            .copied()
    }

    /// The module name an alias stands for, when the alias is a generic instance [4.4].
    ///
    /// "The visible names of the instance are written `Name::member`" and "the import
    /// name is only a local name for it": `Name` is not a module of the program, so
    /// every lookup through it has to be redirected to the instance's own module.
    pub fn instance_module(&self, written_in: &str, alias: &str) -> Option<String> {
        self.instances
            .of_alias(written_in, alias)
            .map(|n| self.instances.module_name(n))
    }

    /// This type with instance `n`'s arguments put in, if it was substituted.
    ///
    /// Lowering asks this of every type it reads out of the checker's facts while it is
    /// emitting an instance: the generic module is checked once [4.4], so its facts name
    /// the module's own types and its parameters, and only this map knows what those are
    /// in the copy being emitted.
    pub fn substituted(&self, instance: usize, id: TypeId) -> Option<TypeId> {
        self.substituted.get(&(instance, id)).copied()
    }

    fn add(&mut self, kind: TypeKind) -> TypeId {
        let id = TypeId(self.kinds.len() as u32);
        self.kinds.push(kind);
        id
    }

    /// Intern a structural type by a key, so that two spellings of `ref array of char`
    /// are one id. Declared types and records never come here.
    fn intern(&mut self, key: String, kind: TypeKind) -> TypeId {
        if let Some(id) = self.interned.get(&key) {
            return *id;
        }
        let id = self.add(kind);
        self.interned.insert(key, id);
        id
    }

    /// Follow `Named` types to what they are declared as.
    /// The scale of a number type: `s` for a `fixed(p, s)`, and 0 for `int` and `byte`,
    /// since "`int` behaves as a `fixed` of scale 0" [7.4]. `None` for anything else.
    ///
    /// This is what `scaleOf(x)` reads [9.5]. A declared type is followed to its
    /// underlying type, because a tag changes what mixes with what, not the scale.
    pub fn scale_of(&self, id: TypeId) -> Option<u32> {
        match self.kind(self.underlying(id)) {
            TypeKind::Fixed { scale, .. } => Some(*scale),
            TypeKind::Int | TypeKind::Byte => Some(0),
            _ => None,
        }
    }

    pub fn underlying(&self, id: TypeId) -> TypeId {
        match self.kind(id) {
            TypeKind::Named { underlying, .. } => self.underlying(*underlying),
            _ => id,
        }
    }

    /// The interned id of a constructed type, if the program formed it. `None` means no
    /// declaration mentions it, which for `task of R` is possible even where a `spawn`
    /// gives one, so callers treat it as "unknown" and not as an error.
    pub fn find(&self, want: &TypeKind) -> Option<TypeId> {
        (0..self.len())
            .map(|i| TypeId(i as u32))
            .find(|id| self.kind(*id) == want)
    }

    /// A predefined type by the name it is interned under.
    ///
    /// Always present for `int`, `bool`, `char` and `byte`, which `build` interns first
    /// so that their ids are stable and small. An `Option` for the same reason as
    /// `interned_ref_array_of_char`: a `Types` built by hand in a test has none of them.
    pub fn interned(&self, name: &str) -> Option<TypeId> {
        self.interned.get(name).copied()
    }

    /// `String` as the library declares it: `ref array of char` [3.4].
    ///
    /// Always present: `build` interns it, because `std`'s signatures are stated in it.
    /// Still an `Option`, because a `Types` built by hand in a test has no predefined
    /// types at all.
    pub fn interned_ref_array_of_char(&self) -> Option<TypeId> {
        let ch = *self.interned.get("char")?;
        self.interned.get(&format!("refarrayof{}", ch.0)).copied()
    }

    /// The id of `ref T`, or of `ref array of T`, if the graph holds it.
    ///
    /// Finds, never interns: the graph is built once, and a second id for one type would
    /// break name equivalence [3.5].
    pub fn reference_to(&self, inner: TypeId, array: bool) -> Option<TypeId> {
        let key = if array {
            format!("refarrayof{}", inner.0)
        } else {
            format!("ref{}", inner.0)
        };
        self.interned.get(&key).copied()
    }

    /// `true` for `tap R` and `tap array of T`: a non-owning reference [7.6].
    pub fn is_tap(&self, id: TypeId) -> bool {
        matches!(
            self.kind(self.underlying(id)),
            TypeKind::Tap(_) | TypeKind::TapArray(_)
        )
    }

    /// `true` for `ref R` and `ref array of T`: owning in a field, an element or a
    /// local, and a borrow as a parameter [7.6].
    pub fn is_ref(&self, id: TypeId) -> bool {
        matches!(
            self.kind(self.underlying(id)),
            TypeKind::Ref(_) | TypeKind::RefArray(_)
        )
    }

    /// `true` when `tap` is the tap form of the reference type `owner` — `tap R` beside
    /// `ref R`, or `tap array of T` beside `ref array of T`. Assigning the one to the
    /// other takes a tap, which is the only way to make one [7.6].
    pub fn taps_the_same(&self, tap: TypeId, owner: TypeId) -> bool {
        match (
            self.kind(self.underlying(tap)),
            self.kind(self.underlying(owner)),
        ) {
            (TypeKind::Tap(a), TypeKind::Ref(b)) => a == b,
            (TypeKind::TapArray(a), TypeKind::RefArray(b)) => a == b,
            _ => false,
        }
    }

    /// The tag of a value of this type, if it has one [7.4].
    ///
    /// "A value whose type is a named type has that name as its tag. Plain `int` and
    /// `fixed` values, and literals, have no tag."
    pub fn tag(&self, id: TypeId) -> Option<(&str, &str)> {
        match self.kind(id) {
            TypeKind::Named {
                module,
                name,
                underlying,
            } => {
                // Only a *number* type carries a tag; `type S is String;` names a
                // reference type, which the tag rules do not mention.
                match self.kind(self.underlying(*underlying)) {
                    TypeKind::Int | TypeKind::Fixed { .. } => Some((module, name)),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// The tag of a value of this type as a type id, if it has one [7.4].
    ///
    /// `tag` renders a tag for a message; this one compares two of them. Two tags are
    /// the same tag when they are the same declared type, which is what [3.5] means by
    /// compatibility by name: `type Dollars is fixed(12,2);` and
    /// `type Euros is fixed(12,2);` are two tags, and so are `type A is Dollars;` and
    /// `Dollars` itself.
    pub fn tag_id(&self, id: TypeId) -> Option<TypeId> {
        self.tag(id).map(|_| id)
    }

    /// The declared name a value of this type carries, if any.
    ///
    /// This is `tag_id` without [7.4]'s restriction to numbers: it answers "was this
    /// value's type written as `type Name is ...`?" for every type, which is what the
    /// assignment rule of amendment A-005 needs. An *unnamed* type — `fixed(9,2)`,
    /// `ref array of char`, the type of `new(array of char, n)` — gives `None`, and a
    /// value of such a type may be assigned to a variable of a named type whose
    /// underlying type it matches.
    pub fn named_id(&self, id: TypeId) -> Option<TypeId> {
        match self.kind(id) {
            TypeKind::Named { .. } => Some(id),
            _ => None,
        }
    }

    /// The zero value [3.3].
    pub fn zero(&self, id: TypeId) -> Zero {
        match self.kind(id) {
            // A named type zeroes as what it is declared as.
            TypeKind::Named { underlying, .. } => self.zero(*underlying),
            TypeKind::Int => Zero::Int,
            TypeKind::Bool => Zero::Bool,
            TypeKind::Char => Zero::Char,
            TypeKind::Byte => Zero::Int,
            TypeKind::Fixed { .. } => Zero::Fixed,
            TypeKind::Record { .. } | TypeKind::Array { .. } => Zero::Aggregate,
            TypeKind::Ref(_)
            | TypeKind::RefArray(_)
            | TypeKind::Tap(_)
            | TypeKind::TapArray(_)
            | TypeKind::Inbox(_)
            | TypeKind::Mailbox(_)
            | TypeKind::Reply(_)
            | TypeKind::View(_)
            | TypeKind::Publisher(_)
            | TypeKind::Task(_)
            | TypeKind::Opaque { .. } => Zero::Nil,
            // A generic parameter's zero is the argument's; inside the module it is
            // opaque and nothing may be assumed [4.4].
            TypeKind::Parameter { .. } => Zero::Aggregate,
            TypeKind::Error => Zero::Int,
        }
    }

    /// Is `=` defined on this type? [7.1]
    ///
    /// "`=` compares values. It is defined on `int`, `bool`, `char`, `fixed`, and on
    /// records and arrays that contain no references, mailboxes, replies, views,
    /// publishers, tasks or files."
    pub fn has_equality(&self, id: TypeId) -> bool {
        self.equality_blocker(id).is_none()
    }

    /// What stops `=` working on this type, if anything: the offending type, so that a
    /// diagnostic can say *why* a record cannot be compared.
    pub fn equality_blocker(&self, id: TypeId) -> Option<TypeId> {
        match self.kind(self.underlying(id)) {
            TypeKind::Int
            | TypeKind::Byte
            | TypeKind::Bool
            | TypeKind::Char
            | TypeKind::Fixed { .. } => None,
            TypeKind::Record { fields, .. } => {
                fields.iter().find_map(|f| self.equality_blocker(f.ty))
            }
            TypeKind::Array { element, .. } => self.equality_blocker(*element),
            // A generic parameter is opaque: `=` on it is rejected [4.4], and the
            // instance's argument is checked where it is instantiated.
            TypeKind::Parameter { .. } => Some(self.underlying(id)),
            TypeKind::Error => None,
            // Everything else is a reference, a handle or a file.
            _ => Some(self.underlying(id)),
        }
    }

    /// Is `~` defined on this type? [7.1]: "only on references, mailboxes and views
    /// (and `nil`)".
    pub fn has_identity(&self, id: TypeId) -> bool {
        matches!(
            self.kind(self.underlying(id)),
            TypeKind::Ref(_)
                | TypeKind::RefArray(_)
                | TypeKind::Tap(_)
                | TypeKind::TapArray(_)
                | TypeKind::Mailbox(_)
                | TypeKind::View(_)
                | TypeKind::Error
        )
    }

    /// How a type is written in a diagnostic.
    pub fn describe(&self, id: TypeId) -> String {
        match self.kind(id) {
            TypeKind::Int => "int".to_owned(),
            TypeKind::Bool => "bool".to_owned(),
            TypeKind::Char => "char".to_owned(),
            TypeKind::Byte => "byte".to_owned(),
            TypeKind::Fixed { precision, scale } => format!("fixed({precision}, {scale})"),
            TypeKind::Named { module, name, .. } => format!("{module}::{name}"),
            TypeKind::Record { .. } => "a record".to_owned(),
            TypeKind::Array { length, element } => {
                format!("array [{length}] of {}", self.describe(*element))
            }
            TypeKind::Ref(inner) => format!("ref {}", self.describe(*inner)),
            TypeKind::RefArray(inner) => format!("ref array of {}", self.describe(*inner)),
            TypeKind::Tap(inner) => format!("tap {}", self.describe(*inner)),
            TypeKind::TapArray(inner) => format!("tap array of {}", self.describe(*inner)),
            TypeKind::Inbox(inner) => format!("inbox of {}", self.describe(*inner)),
            TypeKind::Mailbox(inner) => format!("mailbox of {}", self.describe(*inner)),
            TypeKind::Reply(inner) => format!("reply of {}", self.describe(*inner)),
            TypeKind::View(inner) => format!("view of {}", self.describe(*inner)),
            TypeKind::Publisher(inner) => format!("publisher of {}", self.describe(*inner)),
            TypeKind::Task(None) => "task".to_owned(),
            TypeKind::Task(Some(inner)) => format!("task of {}", self.describe(*inner)),
            TypeKind::Opaque { name } => name.clone(),
            TypeKind::Parameter { module, name } => format!("{module}::{name}"),
            TypeKind::Error => "an unknown type".to_owned(),
        }
    }
}

/// Build the program's type graph.
pub fn build(
    loaded: &Loaded,
    consts: &Consts,
    options: &alm_core::options::Options,
    diags: &mut Diagnostics,
) -> Types {
    let mut types = Types::default();

    // The predefined types first, so that their ids are stable and small.
    types.intern("int".to_owned(), TypeKind::Int);
    types.intern("bool".to_owned(), TypeKind::Bool);
    types.intern("char".to_owned(), TypeKind::Char);
    types.intern("byte".to_owned(), TypeKind::Byte);
    // `File` is a predefined opaque reference type [9.3].
    types.intern(
        "File".to_owned(),
        TypeKind::Opaque {
            name: "File".to_owned(),
        },
    );
    // `String` is `ref array of char` [9]. A constructed type, but interned here rather
    // than on first use: `std`'s own signatures are stated in it (abi §12), and those
    // exist whether or not the program being compiled mentions a string.
    let ch = types.intern("char".to_owned(), TypeKind::Char);
    let string = types.intern(format!("refarrayof{}", ch.0), TypeKind::RefArray(ch));
    // And `ref array of String`, for the same reason: it is the result type of `args()`
    // [9.1], so a program that calls it need not have written the type itself.
    types.intern(
        format!("refarrayof{}", string.0),
        TypeKind::RefArray(string),
    );
    // And `ref array of byte`, which is `readBytes`'s result and `writeBytes`'s
    // parameter [9.3] -- the same reason again.
    let byte = types.intern("byte".to_owned(), TypeKind::Byte);
    types.intern(format!("refarrayof{}", byte.0), TypeKind::RefArray(byte));

    // Every declared type gets an id before any body is built, so that a group's
    // members can refer to each other [4.3] and a type can refer to itself through
    // `ref` [4].
    let mut pending: Vec<(String, String, TypeId, ast::Type)> = Vec::new();
    for m in &loaded.modules {
        let Some(program) = &m.program else { continue };
        for param in &program.generics {
            if let ast::GenericParam::Type { name, .. } = param {
                let id = types.add(TypeKind::Parameter {
                    module: m.name.clone(),
                    name: name.text.clone(),
                });
                types
                    .declared
                    .insert((m.name.clone(), name.text.clone()), id);
            }
        }
        for decl in &program.decls {
            if let DeclKind::Type { name, ty } = &decl.kind {
                // A placeholder, filled in once every name has an id.
                let id = types.add(TypeKind::Error);
                types
                    .declared
                    .insert((m.name.clone(), name.text.clone()), id);
                pending.push((m.name.clone(), name.text.clone(), id, ty.clone()));
            }
        }
    }

    // The instances next, before any body: a declared type may be an instance's
    // (`type Names is Table::Table;`), so the instance's types need their ids first. The
    // arguments are resolved here too, and need only ids themselves, which every declared
    // type now has.
    let mut inst = Instantiator {
        consts,
        options,
        params: loaded
            .modules
            .iter()
            .filter_map(|m| m.program.as_ref().map(|p| (m.name.clone(), p)))
            .filter(|(_, p)| !p.generics.is_empty())
            .map(|(name, p)| (name, p.generics.clone()))
            .collect(),
        declared_names: loaded
            .modules
            .iter()
            .filter_map(|m| m.program.as_ref().map(|p| (m.name.clone(), p)))
            .map(|(name, p)| {
                let names = p
                    .decls
                    .iter()
                    .filter_map(|d| match &d.kind {
                        DeclKind::Type { name, .. } => Some(name.text.clone()),
                        _ => None,
                    })
                    .collect();
                (name, names)
            })
            .collect(),
        declared_procs: loaded
            .modules
            .iter()
            .filter_map(|m| m.program.as_ref().map(|p| (m.name.clone(), p)))
            .map(|(name, p)| {
                let procs = p
                    .decls
                    .iter()
                    .filter_map(|d| match &d.kind {
                        DeclKind::Proc { name, .. } => Some(name.text.clone()),
                        _ => None,
                    })
                    .collect();
                (name, procs)
            })
            .collect(),
        queue: Vec::new(),
    };
    for m in &loaded.modules {
        let Some(program) = &m.program else { continue };
        for (alias, line, at) in instance_lines(program) {
            // A generic module's own instance lines are interned here with its parameters
            // standing for themselves; `remap_module` turns those into the real instances
            // once the outer arguments are known [4.4].
            let Some((args, bind)) =
                inst.arguments(&mut types, &m.name, line, &BTreeMap::new(), diags)
            else {
                continue;
            };
            if let Some(n) = inst.discover(&mut types, &line.generic.text, args, bind, at, diags) {
                types.instances.bind_alias(&m.name, alias, n);
            }
        }
    }

    // Now build each declared type's body.
    for (module, name, id, ty) in &pending {
        let underlying = {
            let mut builder = Builder {
                module,
                types: &mut types,
                consts,
                options,
                diags,
            };
            builder.build(ty)
        };
        types.kinds[id.0 as usize] = TypeKind::Named {
            module: module.clone(),
            name: name.clone(),
            underlying,
        };
    }

    // With the generic modules' bodies built, each instance's copy of them can be made.
    // Filling one can discover another -- a generic module that instantiates a second one
    // with a type built from its own parameter -- so this drains rather than iterates.
    while let Some(n) = inst.queue.pop() {
        let Some(entry) = types.instances.get(n).cloned() else {
            continue;
        };
        let names = inst
            .declared_names
            .get(&entry.generic)
            .cloned()
            .unwrap_or_default();
        for name in names {
            // Every declared type, not only the ones another type reaches: a procedure
            // body may name any of them, and `Lookup` must find the instance's copy.
            if let Some(id) = types.declared(&entry.generic, &name) {
                let put = inst.substitute(&mut types, n, id, diags);
                types
                    .declared
                    .insert((types.instances.module_name(n), name), put);
            }
        }
        // And every other type the generic module's own declarations can mention: the
        // types of its procedures' parameters and results, which are not declared types
        // and so have no copy of their own, but which the signature table and lowering
        // must be able to ask about. A type that cannot mention the module is left out,
        // since substituting it is the identity.
        for id in mentions(&types, &entry.generic) {
            inst.substitute(&mut types, n, id, diags);
        }
        // And the generic module's own instance aliases, bound again under this
        // instance's name. `Pairs is Pair(T)` inside a generic module names a different
        // instance in every copy of it [4.4], and lowering resolves `Pairs::swap` by the
        // name of the module it is emitting, not by the name of the file.
        let aliases: Vec<(String, usize)> = types
            .instances
            .aliases_of(&entry.generic)
            .into_iter()
            .collect();
        for (alias, k) in aliases {
            let inner = types.instances.module_name(k);
            let put = inst.remap_module(&mut types, n, &inner, &entry, diags);
            if let Some(k2) = instance_number(&put) {
                types
                    .instances
                    .bind_alias(&types.instances.module_name(n), &alias, k2);
            }
        }
    }

    // The bodies of procedures and shared values use types too, and building them
    // interns anything new, which the later phases need.
    for m in &loaded.modules {
        let Some(program) = &m.program else { continue };
        let mut builder = Builder {
            module: &m.name,
            types: &mut types,
            consts,
            options,
            diags,
        };
        for decl in &program.decls {
            builder.walk_decl(decl);
        }
    }

    // And substitute again, because that walk is where a generic module's *signatures*
    // are interned -- `b: ref Box` is not a declared type and no declared type reaches it,
    // so it did not exist when the drain above asked `mentions` what to substitute. Its
    // parameter then stayed `ref Holder::Box` while the caller's variable was
    // `ref Holder$0::Box`, and [7.2]'s "its type must match exactly" refused every call
    // taking a reference to an instance's own record.
    //
    // A second pass and not a move, because the drain has to come *first* as well: it is
    // what creates the instance's declared types, which this walk resolves `ref A::Box`
    // against. `substitute` is memoized and claims its placeholders, so running it twice
    // over a type it has already done is a map lookup.
    let generics: Vec<String> = (0..types.instances.len())
        .filter_map(|n| types.instances.get(n).map(|e| e.generic.clone()))
        .collect();
    for (n, generic) in generics.iter().enumerate() {
        for id in mentions(&types, generic) {
            inst.substitute(&mut types, n, id, diags);
        }
    }

    check_cycles(&types, &pending, diags);
    types
}

/// Resolves a type's syntax to an already-interned id, without interning anything.
///
/// The graph is built once (`build`); a later phase asking "what type is this `var`?"
/// must find the same id, not make a new one, or two spellings of one type would
/// compare unequal and name equivalence would be broken [3.5].
pub struct Lookup<'a> {
    pub module: &'a str,
    pub types: &'a Types,
    /// Needed to rebuild the key of an `array [n] of T` or a `fixed(p, s)`, whose keys
    /// hold the *values* of their constant expressions.
    pub consts: &'a Consts,
}

impl Lookup<'_> {
    /// The id of this type, if the graph holds it. `None` when it does not — a type
    /// whose construction reported an error, or one mentioning a name that does not
    /// resolve — in which case the caller treats the type as unknown rather than
    /// guessing.
    pub fn resolve(&mut self, ty: &ast::Type) -> Option<TypeId> {
        // A named type is found by name, not by a key: that is what name equivalence
        // means [3.5].
        if let ast::TypeKind::Named(q) = &ty.kind {
            return self.named(q);
        }
        let key = self.key(ty)?;
        self.types.interned.get(&key).copied()
    }

    /// The interning key of a type, matching the keys `Builder` writes.
    fn key(&mut self, ty: &ast::Type) -> Option<String> {
        Some(match &ty.kind {
            ast::TypeKind::Int => "int".to_owned(),
            ast::TypeKind::Bool => "bool".to_owned(),
            ast::TypeKind::Char => "char".to_owned(),
            ast::TypeKind::Byte => "byte".to_owned(),
            ast::TypeKind::Ref(q) => format!("ref{}", self.named(q)?.0),
            ast::TypeKind::Tap(q) => format!("tap{}", self.named(q)?.0),
            ast::TypeKind::TapArray(inner) => {
                format!("taparrayof{}", self.id(inner)?.0)
            }
            ast::TypeKind::RefArray(inner) => {
                format!("refarrayof{}", self.id(inner)?.0)
            }
            ast::TypeKind::Inbox(q) => format!("inboxof{}", self.named(q)?.0),
            ast::TypeKind::Mailbox(q) => format!("mailboxof{}", self.named(q)?.0),
            ast::TypeKind::Reply(q) => format!("replyof{}", self.named(q)?.0),
            ast::TypeKind::View(q) => format!("viewof{}", self.named(q)?.0),
            ast::TypeKind::Publisher(q) => format!("publisherof{}", self.named(q)?.0),
            ast::TypeKind::Task(None) => "task".to_owned(),
            ast::TypeKind::Task(Some(q)) => format!("taskof{}", self.named(q)?.0),
            ast::TypeKind::Fixed { precision, scale } => {
                let p = self.constant(precision)?;
                let s = self.constant(scale)?;
                format!("fixed({p},{s})")
            }
            ast::TypeKind::Array { length, element } => {
                let n = self.constant(length)?;
                format!("array[{n}]of{}", self.id(element)?.0)
            }
            // A record is its own type [3.5], so it cannot be found by structure at
            // all: an inline `var r: record ... end;` has no key, and the caller treats
            // its type as unknown. Declared records are found by name instead.
            ast::TypeKind::Record { .. } | ast::TypeKind::Named(_) => return None,
        })
    }

    fn id(&mut self, ty: &ast::Type) -> Option<TypeId> {
        self.resolve(ty)
    }

    /// A constant that must be a non-negative `int`, evaluated silently: any error in
    /// it was reported when the graph was built, and reporting again here would double
    /// every such diagnostic.
    fn constant(&mut self, expr: &ast::Expr) -> Option<i64> {
        let mut quiet = Diagnostics::new();
        match crate::consts::evaluate_expr(self.module, self.consts, expr, &mut quiet) {
            Some(crate::consts::ConstValue::Int(v)) if v >= 0 => Some(v),
            _ => None,
        }
    }

    pub fn named(&mut self, q: &ast::QIdent) -> Option<TypeId> {
        let written = q
            .module
            .as_ref()
            .map(|m| m.text.as_str())
            .unwrap_or(self.module);
        // An instance alias is not a module of the program [4.4]: `Numbers::Stack` is a
        // type of the instance, not of the generic module, and the two differ in exactly
        // the way that matters -- `Stack(int)` and `Stack(bool)` would otherwise be one
        // type.
        let redirected = self.types.instance_module(self.module, written);
        let module = redirected.as_deref().unwrap_or(written);
        if let Some(id) = self.types.declared(module, &q.name.text) {
            return Some(id);
        }
        // `Net::Listener` [9.7], interned by `Builder::named` for the reason given there.
        if q.module.as_ref().is_some_and(|m| m.text == "Net") && q.name.text == "Listener" {
            return self.types.interned.get("Listener").copied();
        }
        // The library's types [9].
        if q.module.as_ref().is_none_or(|m| m.text == "std") {
            let key = match q.name.text.as_str() {
                "String" => {
                    let ch = *self.types.interned.get("char")?;
                    format!("refarrayof{}", ch.0)
                }
                "File" => "File".to_owned(),
                "Version" | "Round" => "fixed(36,0)".to_owned(),
                _ => return None,
            };
            return self.types.interned.get(&key).copied();
        }
        None
    }
}

/// Builds types from their syntax, interning as it goes.
struct Builder<'a, 'd> {
    module: &'a str,
    types: &'a mut Types,
    consts: &'a Consts,
    options: &'a alm_core::options::Options,
    diags: &'d mut Diagnostics,
}

impl Builder<'_, '_> {
    fn build(&mut self, ty: &ast::Type) -> TypeId {
        match &ty.kind {
            ast::TypeKind::Int => self.types.intern("int".to_owned(), TypeKind::Int),
            ast::TypeKind::Bool => self.types.intern("bool".to_owned(), TypeKind::Bool),
            ast::TypeKind::Char => self.types.intern("char".to_owned(), TypeKind::Char),
            ast::TypeKind::Byte => self.types.intern("byte".to_owned(), TypeKind::Byte),
            ast::TypeKind::Fixed { precision, scale } => {
                let p = self.constant(precision, "the precision of a `fixed` type");
                let s = self.constant(scale, "the scale of a `fixed` type");
                match (p, s) {
                    (Some(p), Some(s)) => self.fixed(p, s, ty.span),
                    _ => self.types.add(TypeKind::Error),
                }
            }
            ast::TypeKind::Array { length, element } => {
                let element = self.build(element);
                match self.constant(length, "the length of an array") {
                    Some(n) if n < 0 => {
                        self.diags
                            .error(length.span, format!("an array cannot have {n} elements"));
                        self.types.add(TypeKind::Error)
                    }
                    Some(n) => {
                        let key = format!("array[{n}]of{}", element.0);
                        self.types.intern(
                            key,
                            TypeKind::Array {
                                length: n as u64,
                                element,
                            },
                        )
                    }
                    None => self.types.add(TypeKind::Error),
                }
            }
            ast::TypeKind::Record { fields } => {
                // Every `record` declaration is its own type [3.5], so this is never
                // interned: two identical records are different types.
                let mut built = Vec::with_capacity(fields.len());
                let mut seen: BTreeMap<String, Span> = BTreeMap::new();
                for f in fields {
                    let ty = self.build(&f.ty);
                    if let Some(first) = seen.get(&f.name.text) {
                        self.diags.push(
                            Diagnostic::error(
                                f.name.span,
                                format!("this record already has a field `{}`", f.name.text),
                            )
                            .note(*first, "the first one is here"),
                        );
                        continue;
                    }
                    seen.insert(f.name.text.clone(), f.name.span);
                    built.push(Field {
                        name: f.name.text.clone(),
                        private: f.private,
                        ty,
                        span: f.name.span,
                    });
                }
                self.types.add(TypeKind::Record {
                    module: self.module.to_owned(),
                    fields: built,
                })
            }
            ast::TypeKind::Named(q) => self.named(q),
            ast::TypeKind::Ref(q) => {
                let inner = self.named(q);
                self.types
                    .intern(format!("ref{}", inner.0), TypeKind::Ref(inner))
            }
            ast::TypeKind::RefArray(element) => {
                let element = self.build(element);
                self.types.intern(
                    format!("refarrayof{}", element.0),
                    TypeKind::RefArray(element),
                )
            }
            ast::TypeKind::Tap(q) => {
                let inner = self.named(q);
                self.types
                    .intern(format!("tap{}", inner.0), TypeKind::Tap(inner))
            }
            ast::TypeKind::TapArray(element) => {
                let element = self.build(element);
                self.types.intern(
                    format!("taparrayof{}", element.0),
                    TypeKind::TapArray(element),
                )
            }
            ast::TypeKind::Inbox(q) => self.of(q, "inbox", TypeKind::Inbox),
            ast::TypeKind::Mailbox(q) => self.of(q, "mailbox", TypeKind::Mailbox),
            ast::TypeKind::Reply(q) => self.of(q, "reply", TypeKind::Reply),
            ast::TypeKind::View(q) => self.of(q, "view", TypeKind::View),
            ast::TypeKind::Publisher(q) => self.of(q, "publisher", TypeKind::Publisher),
            ast::TypeKind::Task(None) => self.types.intern("task".to_owned(), TypeKind::Task(None)),
            ast::TypeKind::Task(Some(q)) => {
                let inner = self.named(q);
                self.types
                    .intern(format!("taskof{}", inner.0), TypeKind::Task(Some(inner)))
            }
        }
    }

    fn of(&mut self, q: &ast::QIdent, label: &str, wrap: fn(TypeId) -> TypeKind) -> TypeId {
        let inner = self.named(q);
        self.types
            .intern(format!("{label}of{}", inner.0), wrap(inner))
    }

    fn fixed(&mut self, precision: i64, scale: i64, span: Span) -> TypeId {
        // [7.4]: "`p` may be any positive constant with no upper limit, and `s` must
        // satisfy 0 <= s <= p."
        if precision < 1 {
            self.diags.error(
                span,
                format!("a `fixed` type needs at least one digit, not {precision} [7.4]"),
            );
            return self.types.add(TypeKind::Error);
        }
        if scale < 0 || scale > precision {
            self.diags.error(
                span,
                format!(
                    "the scale of a `fixed` type must satisfy 0 <= s <= p, and {scale} \
                     is not in 0 to {precision} [7.4]"
                ),
            );
            return self.types.add(TypeKind::Error);
        }
        // [7.4] puts no upper limit on `p`, and nor does this compiler in any way a
        // program could notice: the bound below is about the *representation* of a
        // scale, which is a `u32`. Casting an i64 straight to u32 wrapped, so
        // `fixed(5000000000, 5000000000)` became a narrow type rather than an error.
        let max = self.options.max_digits as i64;
        if precision > max {
            self.diags.error(
                span,
                format!(
                    "this compiler accepts a `fixed` precision up to {max} digits, and \
                     this one asks for {precision}; raise `--max-digits` if you need \
                     more ([7.4] sets no limit of its own)"
                ),
            );
            return self.types.add(TypeKind::Error);
        }
        let (p, s) = (precision as u32, scale as u32);
        self.types.intern(
            format!("fixed({p},{s})"),
            TypeKind::Fixed {
                precision: p,
                scale: s,
            },
        )
    }

    /// A named type, possibly qualified, possibly the library's.
    fn named(&mut self, q: &ast::QIdent) -> TypeId {
        let written = q
            .module
            .as_ref()
            .map(|m| m.text.as_str())
            .unwrap_or(self.module);
        // See `Lookup::named`: an instance alias names the instance's module [4.4].
        let redirected = self.types.instance_module(self.module, written);
        let module = redirected.as_deref().unwrap_or(written);
        if let Some(id) = self.types.declared(module, &q.name.text) {
            return id;
        }
        // `Net::Listener` [9.7], the second of [7.1]'s two "predefined opaque reference
        // types". The rest of `Net` is Phase 7, and a program that names it stops at the
        // first call -- but the *type* has to exist, or a variable declared with it has
        // no id and lowering reports a compiler fault for a program that is merely ahead
        // of the slice. `IrType::Listener` is already the shape it lowers to.
        if q.module.as_ref().is_some_and(|m| m.text == "Net") && q.name.text == "Listener" {
            return self.types.intern(
                "Listener".to_owned(),
                TypeKind::Opaque {
                    name: "Listener".to_owned(),
                },
            );
        }
        // The library's types [9]: `String` is `ref array of char`, `File` is opaque,
        // and `Version` and `Round` are `fixed(36, 0)`.
        if q.module.as_ref().is_none_or(|m| m.text == "std") {
            match q.name.text.as_str() {
                "String" => {
                    let ch = self.types.intern("char".to_owned(), TypeKind::Char);
                    return self
                        .types
                        .intern(format!("refarrayof{}", ch.0), TypeKind::RefArray(ch));
                }
                "File" => {
                    return self.types.intern(
                        "File".to_owned(),
                        TypeKind::Opaque {
                            name: "File".to_owned(),
                        },
                    );
                }
                "Version" | "Round" => {
                    return self.types.intern(
                        "fixed(36,0)".to_owned(),
                        TypeKind::Fixed {
                            precision: 36,
                            scale: 0,
                        },
                    );
                }
                _ => {}
            }
        }
        // Resolution has already reported an unknown name; this is a name that exists
        // but is not a type, or a module whose source is not read yet.
        self.types.add(TypeKind::Error)
    }

    /// A constant that must be an `int`.
    fn constant(&mut self, expr: &ast::Expr, what: &str) -> Option<i64> {
        let value = evaluate_expr(self.module, self.consts, expr, self.diags)?;
        match value {
            ConstValue::Int(v) => Some(v),
            other => {
                self.diags.error(
                    expr.span,
                    format!("{what} must be an `int`, and this is {}", other.describe()),
                );
                None
            }
        }
    }

    /// Build the types a declaration's signature and body mention.
    fn walk_decl(&mut self, decl: &ast::Decl) {
        match &decl.kind {
            DeclKind::Share { ty, .. } => {
                self.build(ty);
            }
            DeclKind::Proc {
                params,
                result,
                body,
                ..
            } => {
                for p in params {
                    match &p.ty {
                        ast::ParamType::Value(t) => {
                            self.build(t);
                        }
                        ast::ParamType::Proc { params, result, .. } => {
                            for t in params {
                                self.build(t);
                            }
                            if let Some(r) = result {
                                self.build(r);
                            }
                        }
                    }
                }
                if let Some(r) = result {
                    self.build(r);
                }
                for v in &body.vars {
                    self.build(&v.ty);
                }
                // And the bodies, because `new(R)` and `new(array of T, n)` **denote**
                // types that may appear nowhere else: a program can allocate a
                // `ref array of byte` without ever declaring a variable of that type.
                // Found by lowering, which asked for the type of a `new` and was told
                // the graph did not hold it.
                for s in &body.body {
                    self.walk_stmt(s);
                }
            }
            _ => {}
        }
    }

    fn walk_stmt(&mut self, s: &ast::Stmt) {
        match &s.kind {
            ast::StmtKind::Assign { target, value, .. } => {
                self.walk_designator(target);
                self.walk_expr(value);
            }
            ast::StmtKind::Call { call, .. } | ast::StmtKind::Defer { call, .. } => {
                for a in &call.args {
                    self.walk_expr(a);
                }
            }
            ast::StmtKind::If { arms, otherwise } => {
                for (c, body) in arms {
                    self.walk_expr(c);
                    for s in body {
                        self.walk_stmt(s);
                    }
                }
                for s in otherwise.iter().flatten() {
                    self.walk_stmt(s);
                }
            }
            ast::StmtKind::While { condition, body } => {
                self.walk_expr(condition);
                for s in body {
                    self.walk_stmt(s);
                }
            }
            ast::StmtKind::Return(Some(e)) => self.walk_expr(e),
            ast::StmtKind::Try { body, handlers } => {
                for s in body {
                    self.walk_stmt(s);
                }
                for h in handlers {
                    for s in &h.body {
                        self.walk_stmt(s);
                    }
                }
            }
            ast::StmtKind::Return(None)
            | ast::StmtKind::Exit
            | ast::StmtKind::Next
            | ast::StmtKind::Raise(_) => {}
        }
    }

    fn walk_designator(&mut self, d: &ast::Designator) {
        for sel in &d.selectors {
            if let ast::Selector::Index(e) = sel {
                self.walk_expr(e);
            }
        }
    }

    fn walk_expr(&mut self, e: &ast::Expr) {
        match &e.kind {
            // The two that denote a type of their own: "`new` yields an owning
            // reference" [7.6], so `new(R)` denotes `ref R` as well as `R`.
            ast::ExprKind::New(ty) => {
                let inner = self.build(ty);
                self.types
                    .intern(format!("ref{}", inner.0), TypeKind::Ref(inner));
            }
            ast::ExprKind::NewArray { element, length } => {
                let inner = self.build(element);
                self.types
                    .intern(format!("refarrayof{}", inner.0), TypeKind::RefArray(inner));
                self.walk_expr(length);
            }
            ast::ExprKind::Designator(d) => self.walk_designator(d),
            ast::ExprKind::Call { call, selectors } => {
                for a in &call.args {
                    self.walk_expr(a);
                }
                for sel in selectors {
                    if let ast::Selector::Index(i) = sel {
                        self.walk_expr(i);
                    }
                }
            }
            ast::ExprKind::Not(x) | ast::ExprKind::Negate(x) | ast::ExprKind::Paren(x) => {
                self.walk_expr(x);
            }
            ast::ExprKind::Binary { left, right, .. } => {
                self.walk_expr(left);
                self.walk_expr(right);
            }
            ast::ExprKind::Str(_) => {
                // A string literal is a `String`, which is `ref array of char` [3.4].
                let ch = self.types.intern("char".to_owned(), TypeKind::Char);
                self.types
                    .intern(format!("refarrayof{}", ch.0), TypeKind::RefArray(ch));
            }
            ast::ExprKind::Int { .. }
            | ast::ExprKind::Fixed { .. }
            | ast::ExprKind::Char(_)
            | ast::ExprKind::Bool(_)
            | ast::ExprKind::Nil => {}
        }
    }
}

/// Report the by-value containment cycles and alias loops [4.3] forbids.
///
/// "A type group cannot contain a cycle of containment by value: a record or
/// fixed-length array may hold another member only through `ref`, unless the other
/// member does not hold it back. An alias loop, such as `type A is B; also type B is
/// A;`, is also an error. Both are compile errors that name the cycle."
fn check_cycles(
    types: &Types,
    declared: &[(String, String, TypeId, ast::Type)],
    diags: &mut Diagnostics,
) {
    // A cycle is one mistake, so it is reported once. Without this, `A` contains `B`
    // contains `A` is reported from both ends: two diagnostics for one fault, which
    // the conformance harness's "one annotation per error line" rule would reject.
    let mut already: Vec<TypeId> = Vec::new();

    for (module, name, id, syntax) in declared {
        if already.contains(id) {
            continue;
        }
        // Walk what this type contains *by value*, following `Named` types and the
        // insides of records and fixed arrays, but never through a `ref` or any other
        // reference: that is exactly what breaks a cycle [4.3].
        let mut path = Vec::new();
        if let Some(cycle) = reaches_by_value(types, *id, *id, &mut path) {
            already.extend(
                cycle
                    .iter()
                    .filter(|t| matches!(types.kind(**t), TypeKind::Named { .. })),
            );
            // Name the cycle [4.3] in terms of *declared* types. The path also runs
            // through the anonymous records and arrays between them, which have no
            // name to give and would only clutter the message.
            let mut named: Vec<String> = Vec::new();
            for step in &cycle {
                if let TypeKind::Named { module, name, .. } = types.kind(*step) {
                    let text = format!("{module}::{name}");
                    if !named.contains(&text) {
                        named.push(text);
                    }
                }
            }
            let what = if named.len() <= 1 {
                format!("`{module}::{name}` contains itself by value")
            } else {
                format!(
                    "these types contain each other by value: {}",
                    named
                        .iter()
                        .map(|n| format!("`{n}`"))
                        .collect::<Vec<_>>()
                        .join(" contains ")
                )
            };
            diags.push(
                Diagnostic::error(
                    syntax.span,
                    format!(
                        "{what}, which cannot be laid out; hold one of them through \
                         `ref` [4.3]"
                    ),
                )
                .note(syntax.span, format!("`{module}::{name}` is declared here")),
            );
        }
    }
}

/// Does `from` reach `target` by value? Returns the path if so.
fn reaches_by_value(
    types: &Types,
    from: TypeId,
    target: TypeId,
    path: &mut Vec<TypeId>,
) -> Option<Vec<TypeId>> {
    if path.len() > 256 {
        // A guard, not a rule: the graph is finite, but a bug here must not hang.
        return None;
    }
    path.push(from);
    let result = match types.kind(from) {
        // An alias chain: `type A is B;` holds a `B` by value, whatever `B` is.
        TypeKind::Named { underlying, .. } => step(types, *underlying, target, path),
        TypeKind::Record { fields, .. } => {
            fields.iter().find_map(|f| step(types, f.ty, target, path))
        }
        TypeKind::Array { element, .. } => step(types, *element, target, path),
        // Everything else either holds nothing by value or holds it through a
        // reference, which breaks the cycle.
        _ => None,
    };
    path.pop();
    result
}

fn step(
    types: &Types,
    next: TypeId,
    target: TypeId,
    path: &mut Vec<TypeId>,
) -> Option<Vec<TypeId>> {
    if next == target {
        return Some(path.clone());
    }
    // Only keep walking through types that can hold something by value, and never
    // revisit, so a shared record is not mistaken for a cycle.
    if path.contains(&next) {
        return None;
    }
    reaches_by_value(types, next, target, path)
}

/// The hard limit on how many instances one program may have.
///
/// [4.4] bounds the *nesting* of instantiations at 32, which `generic::depth` reports.
/// That bound alone does not bound the count: a generic module that instantiates itself
/// with a type built from its own parameter grows a new instance at every step, and the
/// nesting chain is one module long. This is the backstop, so that a program which does
/// that stops with a diagnostic rather than filling memory.
const MAX_INSTANCES: usize = 4096;

/// Every instance line of the program, in the order a reader meets them.
///
/// The top `import` line first, then the declarations in order, because an instance
/// imported among the declarations "can name types, constants and procedures declared
/// above it in the same file" [4.4] -- so the order the file is read in is the order the
/// arguments resolve in.
fn instance_lines(program: &ast::Program) -> Vec<(&str, &ast::Instance, Span)> {
    let mut out = Vec::new();
    for line in &program.imports {
        for item in &line.items {
            if let Some(i) = &item.instance {
                out.push((item.name.text.as_str(), i, item.span));
            }
        }
    }
    for decl in &program.decls {
        if let DeclKind::Instance(line) = &decl.kind {
            for item in &line.items {
                if let Some(i) = &item.instance {
                    out.push((item.name.text.as_str(), i, item.span));
                }
            }
        }
    }
    out
}

/// Makes the instances of the program and their types [4.4].
struct Instantiator<'a> {
    consts: &'a Consts,
    options: &'a alm_core::options::Options,
    /// The `generic` lines of every generic module.
    params: BTreeMap<String, Vec<ast::GenericParam>>,
    /// The declared type names of every module, so an instance can be given the same
    /// ones under its own module name.
    declared_names: BTreeMap<String, Vec<String>>,
    /// The procedures every module declares, to decide where an unqualified `generic
    /// proc` argument comes from: "a module that declares its own procedure of a library
    /// name hides it" [4.1].
    declared_procs: BTreeMap<String, std::collections::BTreeSet<String>>,
    /// Instances whose types have not been filled in yet.
    queue: Vec<usize>,
}

impl Instantiator<'_> {
    /// Intern an instance and give its types their ids, queueing it to be filled in.
    fn discover(
        &mut self,
        types: &mut Types,
        generic: &str,
        args: Vec<Argument>,
        bind: BTreeMap<String, Argument>,
        at: Span,
        diags: &mut Diagnostics,
    ) -> Option<usize> {
        let before = types.instances.len();
        let n = types.instances.intern(generic, args, bind, at);
        // "Already known" is *nothing was interned*, not "the match is the last entry":
        // `n + 1 == before` only recognised a repeat whose instance happened to be the
        // most recent one, so `A is Holder(int), B is Holder(bool), C is Holder(int)` fell
        // through on `C` and gave instance 0 a second set of `Error` placeholders.
        //
        // Harmless while every `discover` runs before the drain -- the placeholders are
        // filled afterwards either way -- which is why no program shows it. It stops being
        // harmless the moment a `discover` happens *during* the drain, which is what
        // `remap_module` does for a generic module that instantiates another: there, fresh
        // placeholders would overwrite types already substituted.
        if types.instances.len() == before {
            // Already known, and already queued or filled.
            return Some(n);
        }
        if types.instances.len() > MAX_INSTANCES {
            diags.error(
                at,
                format!(
                    "this program asks for more than {MAX_INSTANCES} generic instances, \
                     which means a generic module instantiates itself with a type built \
                     from its own parameter [4.4]"
                ),
            );
            return None;
        }
        let module = types.instances.module_name(n);
        // A placeholder per declared type, before any body is substituted: an instance's
        // types refer to each other exactly as the generic module's do [4.3].
        for name in self
            .declared_names
            .get(generic)
            .cloned()
            .unwrap_or_default()
        {
            let id = types.add(TypeKind::Error);
            types.declared.insert((module.clone(), name), id);
        }
        self.queue.push(n);
        Some(n)
    }

    /// The arguments of one instance line, in identity form.
    ///
    /// `outer` is the binding of the module that wrote the line, which is empty for an
    /// ordinary module and holds the parameters of a generic module that instantiates
    /// another one with its own parameters [4.4].
    fn arguments(
        &mut self,
        types: &mut Types,
        written_in: &str,
        inst: &ast::Instance,
        outer: &BTreeMap<String, Argument>,
        diags: &mut Diagnostics,
    ) -> Option<(Vec<Argument>, BTreeMap<String, Argument>)> {
        let want = self.params.get(&inst.generic.text)?.clone();
        let mut args = Vec::with_capacity(want.len());
        let mut bind = BTreeMap::new();
        for (i, param) in want.iter().enumerate() {
            let given = inst.args.get(i);
            let argument = match (param, given) {
                (ast::GenericParam::Type { .. }, Some(ast::GenericArg::Type(t))) => {
                    let id = {
                        let mut builder = Builder {
                            module: written_in,
                            types,
                            consts: self.consts,
                            options: self.options,
                            diags,
                        };
                        builder.build(t)
                    };
                    // A generic module giving its own parameter as an argument: the
                    // argument is that parameter's *value* in the instance being built,
                    // not the parameter itself [4.4].
                    match types.kind(id).clone() {
                        TypeKind::Parameter { ref name, .. } => match outer.get(name) {
                            Some(a) => a.clone(),
                            None => Argument::Type(id),
                        },
                        _ => Argument::Type(id),
                    }
                }
                (ast::GenericParam::Const { .. }, Some(ast::GenericArg::Expr(e))) => {
                    // Reported by `generic::check`, which has the signature table this
                    // pass runs before; here a value that does not resolve is only an
                    // argument that cannot be compared.
                    let mut quiet = Diagnostics::new();
                    match evaluate_expr(written_in, self.consts, e, &mut quiet) {
                        Some(v) => Argument::Const(v),
                        None => types.instances.unknown(),
                    }
                }
                (ast::GenericParam::Proc { .. }, Some(given)) => {
                    match procedure_argument(given) {
                        Some((module, name)) => {
                            // The home module as lowering will call it: an alias is the
                            // instance's module, an unqualified name is this module's,
                            // and a parameter of the writing module is whatever that
                            // parameter is bound to here.
                            let written = module.as_deref().unwrap_or(written_in);
                            if module.is_none()
                                && let Some(a) = outer.get(&name)
                            {
                                a.clone()
                            } else {
                                Argument::Proc(
                                    self.home_of(types, written_in, written, &name),
                                    name,
                                )
                            }
                        }
                        None => types.instances.unknown(),
                    }
                }
                // A kind mismatch or a missing argument: both are resolution's errors
                // [4.4], already reported there.
                _ => types.instances.unknown(),
            };
            bind.insert(parameter_name(param).to_owned(), argument.clone());
            args.push(argument);
        }
        Some((args, bind))
    }

    /// Which module a `generic proc` argument's procedure is declared in.
    ///
    /// The same scope order as a call's [4.1]: the writing module's own declaration
    /// first, then the library, and an instance alias names the instance. Reading it as
    /// the writing module whatever the name was is what made a `stringEqual` argument
    /// come out as a procedure of the *importing* module, which no program defines.
    fn home_of(&self, types: &Types, written_in: &str, written: &str, name: &str) -> String {
        if let Some(instance) = types.instance_module(written_in, written) {
            return instance;
        }
        if written != written_in {
            return written.to_owned();
        }
        if self
            .declared_procs
            .get(written_in)
            .is_some_and(|p| p.contains(name))
        {
            return written_in.to_owned();
        }
        let library = alm_core::library::MODULE;
        if self
            .declared_procs
            .get(library)
            .is_some_and(|p| p.contains(name))
            || alm_core::library::in_runtime(name).is_some()
            || crate::library::lookup(name)
                .is_some_and(|l| l.kind == crate::library::LibraryKind::Procedure)
        {
            return library.to_owned();
        }
        written_in.to_owned()
    }

    /// `id` with instance `n`'s arguments put in.
    fn substitute(
        &mut self,
        types: &mut Types,
        n: usize,
        id: TypeId,
        diags: &mut Diagnostics,
    ) -> TypeId {
        if let Some(got) = types.substituted.get(&(n, id)) {
            return *got;
        }
        let Some(entry) = types.instances.get(n).cloned() else {
            return id;
        };
        // Claim the slot before walking, so a type that reaches itself through `ref`
        // does not recur forever [4]. It is replaced below with the real answer; a `ref`
        // back to this type reads the placeholder's id, which is the right id, because
        // that is the id this walk is computing.
        let placeholder = match types.kind(id).clone() {
            // Only a type of the generic module itself has a copy waiting under the
            // instance's name. A type of another instance is remapped, not copied, and
            // taking a same-named placeholder for it would be the wrong id.
            TypeKind::Named {
                ref module,
                ref name,
                ..
            } if *module == entry.generic => types
                .declared(&types.instances.module_name(n), name)
                .unwrap_or(id),
            _ => id,
        };
        types.substituted.insert((n, id), placeholder);
        let out = match types.kind(id).clone() {
            TypeKind::Parameter { module, name } if module == entry.generic => {
                match entry.bind.get(&name) {
                    Some(Argument::Type(t)) => *t,
                    // A constant or a procedure given where a type parameter is
                    // declared, or an argument already reported: resolution said so.
                    _ => types.add(TypeKind::Error),
                }
            }
            TypeKind::Named {
                module,
                name,
                underlying,
            } => {
                let home = self.remap_module(types, n, &module, &entry, diags);
                let u = self.substitute(types, n, underlying, diags);
                match types.declared(&home, &name) {
                    Some(target) => {
                        // The instance's own copy of a type of the generic module: fill
                        // its body in, since this walk is what fills it.
                        if home != module {
                            types.kinds[target.0 as usize] = TypeKind::Named {
                                module: home,
                                name,
                                underlying: u,
                            };
                        }
                        target
                    }
                    None => id,
                }
            }
            TypeKind::Record { module, fields } => {
                let home = self.remap_module(types, n, &module, &entry, diags);
                let mut built = Vec::with_capacity(fields.len());
                for f in fields {
                    let ty = self.substitute(types, n, f.ty, diags);
                    built.push(Field { ty, ..f });
                }
                // Never interned: every `record` declaration is its own type [3.5], and
                // an instance's record is its own again -- "different arguments give
                // different instances, with different types" [4.4].
                types.add(TypeKind::Record {
                    module: home,
                    fields: built,
                })
            }
            TypeKind::Array { length, element } => {
                let e = self.substitute(types, n, element, diags);
                types.intern(
                    format!("array[{length}]of{}", e.0),
                    TypeKind::Array { length, element: e },
                )
            }
            TypeKind::Ref(t) => self.wrap(types, n, t, "ref", TypeKind::Ref, diags),
            TypeKind::Tap(t) => self.wrap(types, n, t, "tap", TypeKind::Tap, diags),
            TypeKind::RefArray(t) => {
                self.wrap(types, n, t, "refarrayof", TypeKind::RefArray, diags)
            }
            TypeKind::TapArray(t) => {
                self.wrap(types, n, t, "taparrayof", TypeKind::TapArray, diags)
            }
            TypeKind::Inbox(t) => self.wrap(types, n, t, "inboxof", TypeKind::Inbox, diags),
            TypeKind::Mailbox(t) => self.wrap(types, n, t, "mailboxof", TypeKind::Mailbox, diags),
            TypeKind::Reply(t) => self.wrap(types, n, t, "replyof", TypeKind::Reply, diags),
            TypeKind::View(t) => self.wrap(types, n, t, "viewof", TypeKind::View, diags),
            TypeKind::Publisher(t) => {
                self.wrap(types, n, t, "publisherof", TypeKind::Publisher, diags)
            }
            TypeKind::Task(Some(t)) => {
                let i = self.substitute(types, n, t, diags);
                types.intern(format!("taskof{}", i.0), TypeKind::Task(Some(i)))
            }
            // Nothing a parameter can hide in.
            _ => id,
        };
        types.substituted.insert((n, id), out);
        out
    }

    fn wrap(
        &mut self,
        types: &mut Types,
        n: usize,
        inner: TypeId,
        label: &str,
        make: fn(TypeId) -> TypeKind,
        diags: &mut Diagnostics,
    ) -> TypeId {
        let i = self.substitute(types, n, inner, diags);
        // `label` is the whole key but the inner id: `ref`, `tap`, `refarrayof`,
        // `inboxof` and so on, spelled as `Builder` writes them, because two spellings of
        // one type must be one id [3.5].
        types.intern(format!("{label}{}", i.0), make(i))
    }

    /// Which module a type belongs to, once instance `n`'s arguments are put in.
    ///
    /// Three cases. A type of the generic module itself becomes the instance's own. A
    /// type of *another* instance -- which is what a generic module that instantiates
    /// one with its own parameters produces -- becomes the type of the instance those
    /// arguments really name, which may be a new one. Anything else is a plain module,
    /// where no parameter can appear.
    fn remap_module(
        &mut self,
        types: &mut Types,
        n: usize,
        module: &str,
        entry: &crate::instance::Entry,
        diags: &mut Diagnostics,
    ) -> String {
        if module == entry.generic {
            return types.instances.module_name(n);
        }
        let Some(k) = instance_number(module) else {
            return module.to_owned();
        };
        let Some(inner) = types.instances.get(k).cloned() else {
            return module.to_owned();
        };
        let mut args = Vec::with_capacity(inner.args.len());
        let mut bind = BTreeMap::new();
        for (name, a) in inner.bind.iter() {
            let put = match a {
                Argument::Type(t) => {
                    let s = self.substitute(types, n, *t, diags);
                    Argument::Type(s)
                }
                other => other.clone(),
            };
            bind.insert(name.clone(), put);
        }
        for a in &inner.args {
            args.push(match a {
                Argument::Type(t) => {
                    let s = self.substitute(types, n, *t, diags);
                    Argument::Type(s)
                }
                other => other.clone(),
            });
        }
        if args == inner.args {
            return module.to_owned();
        }
        match self.discover(types, &inner.generic, args, bind, inner.at, diags) {
            Some(k2) => types.instances.module_name(k2),
            None => module.to_owned(),
        }
    }
}

/// Every type that mentions a generic module: its parameters, its declared types, its
/// records, and everything built from those.
///
/// Substituting a type outside this set is the identity, so the set is what an instance
/// has to be given a copy of. Computed as a fixpoint because `ref array of Entry` mentions
/// the module only through two layers.
fn mentions(types: &Types, generic: &str) -> Vec<TypeId> {
    let mut hit = vec![false; types.kinds.len()];
    loop {
        let mut grew = false;
        for (i, kind) in types.kinds.iter().enumerate() {
            if hit[i] {
                continue;
            }
            let found = match kind {
                TypeKind::Parameter { module, .. } | TypeKind::Record { module, .. } => {
                    module == generic
                }
                TypeKind::Named {
                    module, underlying, ..
                } => module == generic || hit[underlying.0 as usize],
                TypeKind::Array { element, .. } => hit[element.0 as usize],
                TypeKind::Ref(t)
                | TypeKind::RefArray(t)
                | TypeKind::Tap(t)
                | TypeKind::TapArray(t)
                | TypeKind::Inbox(t)
                | TypeKind::Mailbox(t)
                | TypeKind::Reply(t)
                | TypeKind::View(t)
                | TypeKind::Publisher(t)
                | TypeKind::Task(Some(t)) => hit[t.0 as usize],
                _ => false,
            };
            if found {
                hit[i] = true;
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    hit.iter()
        .enumerate()
        .filter(|(_, h)| **h)
        .map(|(i, _)| TypeId(i as u32))
        .collect()
}

/// The instance number a module name carries, for a name this compiler made.
fn instance_number(module: &str) -> Option<usize> {
    module.rsplit_once('$').and_then(|(_, n)| n.parse().ok())
}

fn parameter_name(param: &ast::GenericParam) -> &str {
    match param {
        ast::GenericParam::Type { name, .. }
        | ast::GenericParam::Const { name, .. }
        | ast::GenericParam::Proc { name, .. } => &name.text,
    }
}

/// The name a `generic proc` argument gives, as `(module, name)`.
fn procedure_argument(given: &ast::GenericArg) -> Option<(Option<String>, String)> {
    // A bare name parses as either, since "`Count` could be a type name or a constant"
    // and so could a procedure's [10].
    match given {
        ast::GenericArg::Type(t) => match &t.kind {
            ast::TypeKind::Named(q) => Some((
                q.module.as_ref().map(|m| m.text.clone()),
                q.name.text.clone(),
            )),
            _ => None,
        },
        ast::GenericArg::Expr(e) => match &e.kind {
            ast::ExprKind::Designator(d) if d.selectors.is_empty() => Some((
                d.base.module.as_ref().map(|m| m.text.clone()),
                d.base.name.text.clone(),
            )),
            _ => None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alm_core::diag::SourceMap;

    /// Build the type graph of a one-module program.
    fn graph(source: &str) -> (Types, Vec<String>) {
        let dir = std::env::temp_dir().join(format!(
            "almc0-types-{}-{:?}",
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
        let consts = crate::consts::evaluate(&loaded, &mut diags);
        let options = alm_core::options::Options::default();
        let types = build(&loaded, &consts, &options, &mut diags);
        let rendered = diags.items().iter().map(|d| d.render(&sources)).collect();
        let _ = std::fs::remove_dir_all(&dir);
        (types, rendered)
    }

    /// Build the type graph of a program with a generic module beside it.
    fn graph_with(main: &str, module: &str, generic: &str) -> Types {
        let dir = std::env::temp_dir().join(format!(
            "almc0-generic-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a writable temporary directory");
        std::fs::write(dir.join("Main.alm"), main).expect("writable");
        std::fs::write(dir.join(format!("{module}.alm")), generic).expect("writable");
        let mut sources = SourceMap::new();
        let mut diags = Diagnostics::new();
        let search = [dir.to_string_lossy().into_owned()];
        let loaded = crate::load::load(
            &dir.join("Main.alm"),
            &search,
            None,
            &mut sources,
            &mut diags,
        );
        assert!(
            !diags.has_errors(),
            "the test source must parse: {:?}",
            diags
                .items()
                .iter()
                .map(|d| d.render(&sources))
                .collect::<Vec<_>>()
        );
        let consts = crate::consts::evaluate(&loaded, &mut diags);
        let options = alm_core::options::Options::default();
        let types = build(&loaded, &consts, &options, &mut diags);
        let errs: Vec<String> = diags.items().iter().map(|d| d.render(&sources)).collect();
        assert!(errs.is_empty(), "unexpected diagnostics: {errs:#?}");
        let _ = std::fs::remove_dir_all(&dir);
        types
    }

    const CELL: &str = "generic type T;\n\
                        type Cell is record value: T; end;\n\
                        proc put(c: Cell, x: T)\n\
                        begin\n\
                        c.value := x;\n\
                        end;\n";

    #[test]
    fn two_names_for_the_same_arguments_are_one_instance() {
        // [4.4]: "The same generic module with the same arguments is one instance,
        // wherever it is imported ... The import name is only a local name for it."
        let t = graph_with(
            "import A is Holder(int), B is Holder(int);\n\
             proc start()\n\
             var x: A::Cell;\n\
             var y: B::Cell;\n\
             begin\n\
             end;\n",
            "Holder",
            CELL,
        );
        assert_eq!(t.instances.len(), 1, "{:?}", t.instances);
        let a = t.declared("Holder$0", "Cell").expect("the instance's type");
        assert_eq!(t.instance_module("Main", "A").as_deref(), Some("Holder$0"));
        assert_eq!(t.instance_module("Main", "B").as_deref(), Some("Holder$0"));
        // And it is not the generic module's own type: that one still holds `T`.
        let generic = t.declared("Holder", "Cell").expect("the generic's type");
        assert_ne!(a, generic);
    }

    #[test]
    fn different_arguments_are_different_instances_with_different_types() {
        // [4.4]: "Different arguments give different instances, with different types and
        // exceptions."
        let t = graph_with(
            "import A is Holder(int), B is Holder(bool);\n\
             proc start()\n\
             var x: A::Cell;\n\
             var y: B::Cell;\n\
             begin\n\
             end;\n",
            "Holder",
            CELL,
        );
        assert_eq!(t.instances.len(), 2, "{:?}", t.instances);
        let a = t
            .declared("Holder$0", "Cell")
            .expect("the first instance's");
        let b = t
            .declared("Holder$1", "Cell")
            .expect("the second instance's");
        assert_ne!(a, b);
        // The argument reached the field, which is the whole point of substituting.
        let field = |id: TypeId| match t.kind(t.underlying(id)) {
            TypeKind::Record { fields, .. } => fields[0].ty,
            other => panic!("not a record: {other:?}"),
        };
        assert_eq!(t.kind(field(a)), &TypeKind::Int);
        assert_eq!(t.kind(field(b)), &TypeKind::Bool);
    }

    #[test]
    fn a_procedures_parameter_type_is_substituted_too() {
        // The signature table and lowering both read these, and they are not declared
        // types, so they have no copy of their own: `substituted` is what answers for
        // them [4.4].
        let t = graph_with(
            "import A is Holder(int);\n\
             proc start()\n\
             var x: A::Cell;\n\
             begin\n\
             end;\n",
            "Holder",
            CELL,
        );
        let parameter = t.declared("Holder", "T").expect("the type parameter");
        assert_eq!(
            t.substituted(0, parameter).map(|id| t.kind(id)),
            Some(&TypeKind::Int)
        );
    }

    fn clean(source: &str) -> Types {
        let (types, errs) = graph(source);
        assert!(errs.is_empty(), "unexpected diagnostics: {errs:#?}");
        types
    }

    fn errors(source: &str) -> Vec<String> {
        let (_, errs) = graph(source);
        assert!(!errs.is_empty(), "expected a diagnostic for {source:?}");
        errs
    }

    #[test]
    fn type_identity_is_by_name() {
        // [3.5]: "two types are the same only if they are the same declared type (or
        // both spell out the same predefined type). Every `record` declaration is its
        // own type."
        let t = clean(
            "type A is record x: int; end;\n\
             type B is record x: int; end;\n\
             type C is int;\n\
             type D is int;\n",
        );
        let a = t.declared("Main", "A").unwrap();
        let b = t.declared("Main", "B").unwrap();
        let c = t.declared("Main", "C").unwrap();
        let d = t.declared("Main", "D").unwrap();
        assert_ne!(a, b, "two identical records are different types");
        assert_ne!(c, d, "two named types of `int` are different types");
        // But the predefined `int` they are declared as is one type.
        assert_eq!(t.underlying(c), t.underlying(d));
    }

    #[test]
    fn a_constructed_type_is_interned_so_two_spellings_are_one_type() {
        // "or both spell out the same predefined type" [3.5]: `ref array of char`
        // written twice is one type, which is what makes `String` usable at all.
        let t =
            clean("proc f(a: ref array of char, b: ref array of char, c: String)\nbegin\nend;\n");
        // Three spellings of the same thing must have produced one id, so the graph
        // holds no duplicate. Counted by element type, not by `RefArray`: the graph is
        // seeded with `ref array of String` too, for `args()`'s result [9.1].
        let count = (0..t.len())
            .filter(|i| match t.kind(TypeId(*i as u32)) {
                TypeKind::RefArray(e) => matches!(t.kind(*e), TypeKind::Char),
                _ => false,
            })
            .count();
        assert_eq!(count, 1, "ref array of char should be interned once");
    }

    #[test]
    fn a_named_number_type_carries_a_tag() {
        // [7.4]: "`type D is fixed(p, s);` and `type D is int;` make named types. A
        // value whose type is a named type has that name as its tag. Plain `int` and
        // `fixed` values, and literals, have no tag."
        let t = clean(
            "type Price is fixed(10, 2);\n\
             type Count is int;\n\
             type Name is String;\n",
        );
        let price = t.declared("Main", "Price").unwrap();
        let count = t.declared("Main", "Count").unwrap();
        let name = t.declared("Main", "Name").unwrap();
        assert_eq!(t.tag(price), Some(("Main", "Price")));
        assert_eq!(t.tag(count), Some(("Main", "Count")));
        // A named *reference* type is not a number type, so the tag rules of [7.4] do
        // not apply to it.
        assert_eq!(t.tag(name), None);
        // And the underlying types are untagged.
        assert_eq!(t.tag(t.underlying(price)), None);
    }

    #[test]
    fn zero_values_follow_section_three_three() {
        // "`int` 0, `bool` false, `char` code 0, `fixed` 0, `ref`, `mailbox`, `reply`,
        // `view`, `publisher`, `task`, `File` and `Listener` `nil`, and aggregates zero
        // in every part."
        let t = clean(
            "type R is record x: int; end;\n\
             type Zs is record\n\
               i: int; b: bool; c: char; f: fixed(5, 2);\n\
               r: ref R; m: mailbox of R; q: reply of R;\n\
               v: view of R; p: publisher of R; h: task; fl: File;\n\
               arr: array [3] of int;\n\
             end;\n",
        );
        let zs = t.declared("Main", "Zs").unwrap();
        let TypeKind::Record { fields, .. } = t.kind(t.underlying(zs)) else {
            panic!("a record")
        };
        let zero_of = |name: &str| {
            let f = fields.iter().find(|f| f.name == name).expect(name);
            t.zero(f.ty)
        };
        assert_eq!(zero_of("i"), Zero::Int);
        assert_eq!(zero_of("b"), Zero::Bool);
        assert_eq!(zero_of("c"), Zero::Char);
        assert_eq!(zero_of("f"), Zero::Fixed);
        for name in ["r", "m", "q", "v", "p", "h", "fl"] {
            assert_eq!(zero_of(name), Zero::Nil, "{name} starts nil");
        }
        assert_eq!(zero_of("arr"), Zero::Aggregate);
        assert_eq!(t.zero(zs), Zero::Aggregate);
    }

    #[test]
    fn equality_is_defined_only_on_reference_free_values() {
        // [7.1]: "`=` ... is defined on `int`, `bool`, `char`, `fixed`, and on records
        // and arrays that contain no references, mailboxes, replies, views,
        // publishers, tasks or files."
        let t = clean(
            "type Plain is record a: int; b: char; end;\n\
             type Nested is record p: Plain; arr: array [2] of bool; end;\n\
             type HasRef is record a: int; r: ref Plain; end;\n\
             type HasTask is record h: task; end;\n\
             type HasFile is record f: File; end;\n\
             type Arr is array [3] of Plain;\n\
             type ArrOfRef is array [3] of ref Plain;\n",
        );
        for name in ["Plain", "Nested", "Arr"] {
            let id = t.declared("Main", name).unwrap();
            assert!(t.has_equality(id), "`=` should be defined on {name}");
        }
        for name in ["HasRef", "HasTask", "HasFile", "ArrOfRef"] {
            let id = t.declared("Main", name).unwrap();
            assert!(!t.has_equality(id), "`=` should not be defined on {name}");
            // And the blocker is reported, so a diagnostic can say which field is the
            // problem rather than just refusing.
            assert!(t.equality_blocker(id).is_some());
        }
    }

    #[test]
    fn identity_is_defined_only_on_references_mailboxes_and_views() {
        // [7.1]: "`~` is defined only on references, mailboxes and views (and `nil`)."
        let t = clean(
            "type R is record x: int; end;\n\
             type Rf is ref R;\n\
             type Mb is mailbox of R;\n\
             type Vw is view of R;\n\
             type Rp is reply of R;\n\
             type Pb is publisher of R;\n\
             type Tk is task;\n\
             type I is int;\n",
        );
        for name in ["Rf", "Mb", "Vw"] {
            assert!(
                t.has_identity(t.declared("Main", name).unwrap()),
                "`~` should be defined on {name}"
            );
        }
        for name in ["Rp", "Pb", "Tk", "I", "R"] {
            assert!(
                !t.has_identity(t.declared("Main", name).unwrap()),
                "`~` should not be defined on {name}"
            );
        }
    }

    #[test]
    fn the_scale_of_a_number_type() {
        // [9.5]: `scaleOf(x)` is "the scale of the `fixed` expression `x`". The value is
        // not observable through the checker — a `fixed` of any scale may be assigned to
        // a `fixed` of any other, that being a rounding step [7.4] — so it is pinned
        // here, at the one place that decides it. Phase 3 lowering is its first user.
        let t = clean(
            "type Price is fixed(9, 2);\n\
             type Rate is Price;\n\
             type Count is int;\n\
             type R is record x: int; end;\n\
             type Zs is record\n\
               p: Price; rt: Rate; n: Count; i: int; y: byte;\n\
               f0: fixed(9, 0); f9: fixed(18, 9);\n\
               b: bool; c: char; r: ref R;\n\
             end;\n",
        );
        let zs = t.declared("Main", "Zs").unwrap();
        let TypeKind::Record { fields, .. } = t.kind(t.underlying(zs)) else {
            panic!("a record")
        };
        let scale_of = |name: &str| {
            let f = fields.iter().find(|f| f.name == name).expect(name);
            t.scale_of(f.ty)
        };
        // A declared type is followed to its underlying type: a tag changes what mixes
        // with what [7.4], not the scale. Two levels of naming included.
        assert_eq!(scale_of("p"), Some(2));
        assert_eq!(scale_of("rt"), Some(2));
        // "`int` behaves as a `fixed` of scale 0" [7.4], named or not; `byte` is an
        // integer too [7.3].
        assert_eq!(scale_of("n"), Some(0));
        assert_eq!(scale_of("i"), Some(0));
        assert_eq!(scale_of("y"), Some(0));
        assert_eq!(scale_of("f0"), Some(0));
        assert_eq!(scale_of("f9"), Some(9));
        // Everything else has no scale at all, rather than a scale of 0.
        for name in ["b", "c", "r"] {
            assert_eq!(scale_of(name), None, "{name} is not a number");
        }
    }

    #[test]
    fn the_fixed_precision_and_scale_rules() {
        // [7.4]: "`p` may be any positive constant with no upper limit, and `s` must
        // satisfy 0 <= s <= p."
        let t = clean("const D is 7;\ntype Money is fixed(D, 2);\n");
        let money = t.declared("Main", "Money").unwrap();
        assert_eq!(
            t.kind(t.underlying(money)),
            &TypeKind::Fixed {
                precision: 7,
                scale: 2
            },
            "the precision came from a constant"
        );
        assert!(errors("type T is fixed(0, 0);\n")[0].contains("at least one digit"));
        assert!(errors("type T is fixed(4, 5);\n")[0].contains("0 <= s <= p"));
        // A precision past what a `u32` scale can represent is refused rather than
        // wrapping into a narrow type.
        let too_wide = errors("type T is fixed(5000000000, 5000000000);\n");
        assert!(
            too_wide[0].contains("accepts a `fixed` precision up to"),
            "{too_wide:?}"
        );
        // The limit is the compiler's, not the language's, so the message says how to
        // raise it (QUESTIONS.md 6).
        assert!(too_wide[0].contains("raise `--max-digits`"), "{too_wide:?}");
        assert!(errors("type T is fixed(4, _1);\n")[0].contains("0 <= s <= p"));
        // A non-constant, and a constant of the wrong kind.
        assert!(errors("type T is fixed(true, 0);\n")[0].contains("must be an `int`"));
    }

    #[test]
    fn an_array_length_comes_from_a_constant() {
        let t = clean("const N is 4;\ntype Buf is array [N * 2] of int;\n");
        let buf = t.declared("Main", "Buf").unwrap();
        let TypeKind::Array { length, .. } = t.kind(t.underlying(buf)) else {
            panic!("an array")
        };
        assert_eq!(*length, 8);
        assert!(errors("type T is array [_1] of int;\n")[0].contains("cannot have -1 elements"));
    }

    #[test]
    fn a_record_cannot_declare_one_field_twice() {
        let d = errors("type R is record x: int; x: bool; end;\n");
        assert!(d[0].contains("already has a field `x`"), "{d:?}");
        assert!(d[0].contains("note:"), "point at the first one: {d:?}");
    }

    #[test]
    fn a_containment_cycle_by_value_is_an_error_naming_the_cycle() {
        // [4.3]: "a record or fixed-length array may hold another member only through
        // `ref`, unless the other member does not hold it back ... compile errors that
        // name the cycle."
        let d = errors(
            "type Tree is record kids: Forest; end;\n\
             also type Forest is record trees: Tree; end;\n",
        );
        assert!(
            d.iter().any(|x| x.contains("contain each other by value")),
            "{d:#?}"
        );
        assert!(
            d.iter().any(|x| x.contains("through `ref`")),
            "say how to fix it: {d:#?}"
        );
    }

    #[test]
    fn a_type_that_holds_itself_by_value_is_an_error() {
        let d = errors("type Loop is record me: Loop; end;\n");
        assert!(d[0].contains("contains itself by value"), "{d:?}");
    }

    #[test]
    fn an_alias_loop_is_an_error() {
        // [4.3]: "An alias loop, such as `type A is B; also type B is A;`, is also an
        // error."
        let d = errors("type A is B;\nalso type B is A;\n");
        assert!(!d.is_empty(), "{d:#?}");
        assert!(
            d.iter().any(|x| x.contains("by value")),
            "an alias loop is a containment cycle: {d:#?}"
        );
    }

    #[test]
    fn a_cycle_through_ref_is_allowed() {
        // The ordinary recursive type, which is the whole point of the `ref` exception.
        assert!(
            clean("type Node is record key: int; left: ref Node; right: ref Node; end;\n")
                .declared("Main", "Node")
                .is_some()
        );
        // And the mutual case from [4.3]'s own example.
        clean(
            "type Tree is record label: int; kids: ref Forest; end;\n\
             also type Forest is record trees: ref array of ref Tree; end;\n",
        );
    }

    #[test]
    fn a_shared_record_is_not_mistaken_for_a_cycle() {
        // Two fields of the same record type is a diamond, not a cycle. A naive walk
        // that does not track the path reports this wrongly.
        clean(
            "type Leaf is record x: int; end;\n\
             type Pair is record a: Leaf; b: Leaf; end;\n\
             type Triple is record p: Pair; q: Pair; r: Leaf; end;\n",
        );
    }

    #[test]
    fn the_library_types_resolve() {
        // [9]: `String` is `ref array of char`, `File` is opaque, `Version` and `Round`
        // are `fixed(36, 0)`.
        let t = clean("type S is String;\ntype F is File;\ntype V is Version;\ntype R is Round;\n");
        let s = t.underlying(t.declared("Main", "S").unwrap());
        assert!(matches!(t.kind(s), TypeKind::RefArray(_)));
        let f = t.underlying(t.declared("Main", "F").unwrap());
        assert!(matches!(t.kind(f), TypeKind::Opaque { .. }));
        for name in ["V", "R"] {
            let id = t.underlying(t.declared("Main", name).unwrap());
            assert_eq!(
                t.kind(id),
                &TypeKind::Fixed {
                    precision: 36,
                    scale: 0
                }
            );
        }
    }

    #[test]
    fn a_generic_type_parameter_is_opaque() {
        // [4.4]: the parameter is a type of the module, and nothing may be assumed
        // about it — in particular `=` is rejected on it.
        let (t, errs) = graph("generic type T;\nproc f(a: T)\nbegin\nend;\n");
        assert!(errs.is_empty(), "{errs:#?}");
        let param = t.declared("Main", "T").unwrap();
        assert!(matches!(t.kind(param), TypeKind::Parameter { .. }));
        assert!(
            !t.has_equality(param),
            "`=` is rejected on an opaque parameter [4.4]"
        );
    }
}
