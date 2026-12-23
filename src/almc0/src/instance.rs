//! Generic instances: identity, numbering, and the names they give [4.4].
//!
//! [4.4] settles the two questions this table answers. "The same generic module with the
//! same arguments is one instance, wherever it is imported. Two arguments are the same
//! when they are the same type, constants of equal value, or the same procedure
//! declaration. The import name is only a local name for it." And: "The types,
//! exceptions, shared values and procedures of an instance exist once per instance."
//!
//! So an instance is a *module* of the compiled program, even though no file declares it:
//! the generic module is checked once with its parameters opaque, and lowering emits one
//! copy of it per instance with the parameters replaced. This table is the bridge between
//! the two — it numbers the instances, names them, and records what each one binds.

use std::collections::BTreeMap;

use alm_core::Span;

use crate::consts::ConstValue;
use crate::types::TypeId;

/// One argument of an instance, in the form that decides instance identity [4.4].
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Argument {
    Type(TypeId),
    /// "constants of equal value": the value itself, not its spelling, so `1.0` and
    /// `1.00` given to the same generic module are one instance.
    Const(ConstValue),
    /// The procedure's home module and name — its *declaration*, not its signature, so
    /// two procedures of the same shape stay different arguments. The module is the one
    /// the procedure is really declared in, with an instance alias already resolved to
    /// the instance's own module name, because that is what lowering has to call.
    Proc(String, String),
    /// Something already reported. The serial makes it equal to nothing, not even to
    /// another `Unknown`, so one bad argument never makes two instances look alike.
    Unknown(u32),
}

/// What one instance is.
#[derive(Clone, Debug)]
pub struct Entry {
    /// The generic module it instantiates.
    pub generic: String,
    /// The arguments, in the order of the `generic` lines.
    pub args: Vec<Argument>,
    /// The same arguments by parameter name, which is what substitution reads.
    pub bind: BTreeMap<String, Argument>,
    /// Where it was first written, for a diagnostic.
    pub at: Span,
}

/// The instances of the program, one entry per distinct (generic module, arguments).
#[derive(Clone, Default, Debug)]
pub struct Instances {
    entries: Vec<Entry>,
    /// (the module that wrote the alias, the alias) → instance number. The writing
    /// module is an instance's own module name when a generic module instantiates
    /// another generic module with its own parameters.
    by_alias: BTreeMap<(String, String), usize>,
    /// Hands out the serial of `Argument::Unknown`.
    unknowns: u32,
}

impl Instances {
    /// The instance number for these arguments, interning on first sight.
    ///
    /// Identity is by value, not by a rendering of the arguments: `Argument` is `Eq`
    /// exactly as [4.4] defines sameness, so the comparison is the rule.
    pub fn intern(
        &mut self,
        generic: &str,
        args: Vec<Argument>,
        bind: BTreeMap<String, Argument>,
        at: Span,
    ) -> usize {
        if let Some(n) = self
            .entries
            .iter()
            .position(|e| e.generic == generic && e.args == args)
        {
            return n;
        }
        self.entries.push(Entry {
            generic: generic.to_owned(),
            args,
            bind,
            at,
        });
        self.entries.len() - 1
    }

    /// A serial for an argument that was already reported.
    pub fn unknown(&mut self) -> Argument {
        self.unknowns += 1;
        Argument::Unknown(self.unknowns)
    }

    /// Record that `alias`, written in `module`, names instance `n`.
    pub fn bind_alias(&mut self, module: &str, alias: &str, n: usize) {
        self.by_alias
            .insert((module.to_owned(), alias.to_owned()), n);
    }

    /// The instance an alias names, if it is one.
    pub fn of_alias(&self, module: &str, alias: &str) -> Option<usize> {
        self.by_alias
            .get(&(module.to_owned(), alias.to_owned()))
            .copied()
    }

    /// The instance aliases one module wrote, as `(alias, instance)`.
    pub fn aliases_of(&self, module: &str) -> Vec<(String, usize)> {
        self.by_alias
            .iter()
            .filter(|((m, _), _)| m == module)
            .map(|((_, alias), n)| (alias.clone(), *n))
            .collect()
    }

    pub fn get(&self, n: usize) -> Option<&Entry> {
        self.entries.get(n)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The module name of an instance.
    ///
    /// `$` cannot occur in an identifier, so no source module can be named this and no
    /// instance can collide with one. The same separator already marks the compiler's
    /// own helper procedures (`abi.md` §12.1), for the same reason.
    pub fn module_name(&self, n: usize) -> String {
        match self.entries.get(n) {
            Some(e) => format!("{}${n}", e.generic),
            None => format!("?${n}"),
        }
    }

    /// Whether a module name is an instance's rather than a source file's.
    pub fn is_instance(name: &str) -> bool {
        name.contains('$')
    }
}
