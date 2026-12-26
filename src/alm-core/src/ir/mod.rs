//! The Alúma IR: types, places and instructions.
//!
//! `documentation/ir.md` is normative for this module, and for `almc`'s own copy of it.
//! The canonical serialization of what is defined here is the **self-hosting boundary**
//! (plan §0): the fixpoint test `almc.2.ir == almc.3.ir` and the `almc0`-vs-`almc`
//! differential (ADR-013) are byte comparisons on a file in this format. So every
//! choice here is made twice — once for what it means, and once for whether two
//! independent compilers can be made to agree on it from the source alone.
//!
//! Three properties follow from that and are load-bearing throughout:
//!
//! - **Tables are in first-occurrence order** (ADR-008), never sorted and never hashed.
//!   The orders are therefore a function of the lowering traversal, which is why
//!   `Types::intern` appends rather than inserting.
//! - **Nothing carries a host path, a timestamp or a pointer.** A span is not stored;
//!   source text is (§6.1 of `ir.md`), because the report of [7.5] needs the text at run
//!   time when the source file is absent.
//! - **Charge sites are instructions**, not annotations, and are never coalesced
//!   (ADR-005): a task yields exactly where its budget crosses zero, so folding charges
//!   moves an observable yield point.

pub mod binary;
pub mod regions;
pub mod verify;

use std::collections::BTreeMap;

use crate::steps;

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// An index into a program's type table.
///
/// Two declared types with identical layout are different ids, because [3.5] makes them
/// different types and both [8.4]'s accounting and [7.5]'s reports key on the entry.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct TypeId(pub u32);

/// One entry of the type table (`ir.md` §2).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum IrType {
    Int,
    Bool,
    Char,
    /// 8-bit unsigned [7.3]. One unit alone or as a field; an array of `n` is ⌈n/8⌉.
    Byte,
    /// `fixed(p, s)`: ⌈p/18⌉ units, which is also its limb count (ADR-007).
    Fixed {
        precision: u32,
        scale: u32,
    },
    /// Fields in declaration order. The offset is the field's start in units, which is
    /// what makes [8.4]'s record size the sum of its fields plus a header.
    /// A declared record [3.3].
    ///
    /// Identified by `module::name` and **not** by its fields, which is what lets a
    /// record refer to itself: `Node` is declared, then its field `next: ref Node` is
    /// interned against the id the declaration already has. Nominal identity is also
    /// what [3.5] asks for — two declared types with one layout stay distinct.
    Record {
        module: String,
        name: String,
        fields: Vec<Field>,
    },
    /// `array [n] of T`: a value, with no header of its own [8.4].
    Array {
        length: u64,
        element: TypeId,
    },
    /// `ref R` — **owning** in a field, element or local, a borrow as a parameter [7.6].
    Ref(TypeId),
    /// `tap R` — non-owning anywhere, and stale once its owner releases [7.6].
    Tap(TypeId),
    RefArray(TypeId),
    TapArray(TypeId),
    Inbox(TypeId),
    Mailbox(TypeId),
    Reply(TypeId),
    View(TypeId),
    Publisher(TypeId),
    Task,
    File,
    Listener,
    /// A procedure parameter's type [7.2]: a code address and nothing else.
    ///
    /// Second-class, so it is not a place a program can assign to or store: it exists as
    /// a frame slot only because a call through one names the slot it came in on. The
    /// shape is here so that a call through it can be checked against the procedure whose
    /// address was given, which is the one thing nothing else in the artifact knows. A
    /// `None` parameter type is one the front end could not resolve and has reported;
    /// it matches anything, as it does in the signature table.
    Procedure {
        params: Vec<Option<TypeId>>,
        result: Option<TypeId>,
        /// So that "no result" and "a result that did not resolve" stay apart.
        has_result: bool,
    },
    /// `type D is T;` — its own type [3.5], and a tag when `T` is a number [7.4]. Every
    /// layout question forwards to `underlying`: a tag changes what mixes with what,
    /// never a layout.
    Named {
        module: String,
        name: String,
        underlying: TypeId,
    },
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Field {
    pub name: String,
    pub ty: TypeId,
    /// Start of the field within the record, in units.
    pub offset: u64,
}

/// The program's type table, in first-occurrence order (ADR-008).
#[derive(Default, Debug)]
pub struct Types {
    entries: Vec<IrType>,
    /// Interning index. A `BTreeMap` and not a `HashMap`: nothing that reaches the
    /// artifact may iterate in hash order, and the habit is cheaper to keep than to
    /// audit (ADR-008).
    index: BTreeMap<String, u32>,
}

impl Types {
    /// Add a type, or return the id it already has.
    ///
    /// Appends, so the table's order is the lowering traversal's order and not a sort.
    pub fn intern(&mut self, ty: IrType) -> TypeId {
        let key = key_of(&ty);
        if let Some(id) = self.index.get(&key) {
            let id = TypeId(*id);
            // Interning a record whose fields are known, over a forward declaration that
            // reserved the id, fills the declaration in. The reverse never happens: a
            // bare `declare_record` after the fields are known is a no-op.
            if let IrType::Record { fields, .. } = &ty
                && !fields.is_empty()
            {
                if let IrType::Record { fields: have, .. } = &self.entries[id.0 as usize] {
                    assert!(
                        have.is_empty() || have == fields,
                        "a record was interned twice with different fields"
                    );
                }
                self.entries[id.0 as usize] = ty;
            }
            return id;
        }
        let id = u32::try_from(self.entries.len()).expect("a program has fewer than 2^32 types");
        self.entries.push(ty);
        self.index.insert(key, id);
        TypeId(id)
    }

    /// Reserve an id for a record before its fields are known.
    ///
    /// The two-phase form exists for one reason: a record whose field is a `ref` to
    /// itself. Interning the field's type needs the record's id, and interning the
    /// record needs the field's — so one of them must come first with a hole in it.
    /// Lowering declares every record of a module, then defines them.
    pub fn declare_record(&mut self, module: &str, name: &str) -> TypeId {
        self.intern(IrType::Record {
            module: module.to_owned(),
            name: name.to_owned(),
            fields: Vec::new(),
        })
    }

    /// Fill in a declared record's fields.
    pub fn define_record(&mut self, id: TypeId, fields: Vec<Field>) {
        match &mut self.entries[id.0 as usize] {
            IrType::Record { fields: have, .. } => *have = fields,
            other => panic!("type {} is {other:?}, not a record", id.0),
        }
    }

    pub fn get(&self, id: TypeId) -> &IrType {
        &self.entries[id.0 as usize]
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (TypeId, &IrType)> {
        self.entries
            .iter()
            .enumerate()
            .map(|(i, t)| (TypeId(i as u32), t))
    }

    /// Follow `Named` to the type that decides layout.
    pub fn underlying(&self, id: TypeId) -> TypeId {
        match self.get(id) {
            IrType::Named { underlying, .. } => self.underlying(*underlying),
            _ => id,
        }
    }

    /// Size in units [8.4].
    ///
    /// The table of [8.4] is normative, so this is not an estimate of a layout: it *is*
    /// the layout's specification, and a backend that cannot be counted by it does not
    /// conform.
    pub fn units(&self, id: TypeId) -> u64 {
        match self.get(self.underlying(id)) {
            IrType::Int
            | IrType::Bool
            | IrType::Char
            | IrType::Byte
            | IrType::Ref(_)
            | IrType::Tap(_)
            | IrType::RefArray(_)
            | IrType::TapArray(_)
            | IrType::Inbox(_)
            | IrType::Mailbox(_)
            | IrType::Reply(_)
            | IrType::Publisher(_)
            | IrType::Task
            | IrType::File
            | IrType::Listener
            // A code address: one word, like every reference-shaped thing [8.4].
            | IrType::Procedure { .. } => steps::SCALAR_UNITS,
            // "1, and after its owner has ended, 1 plus the units of its last version"
            // [8.4]. The second case is dynamic, so the static size is 1.
            IrType::View(_) => steps::SCALAR_UNITS,
            IrType::Fixed { precision, .. } => steps::fixed_limbs(*precision),
            IrType::Record { fields, .. } => {
                steps::record_units(fields.iter().map(|f| self.units(f.ty)))
            }
            IrType::Array { length, element } => self.elements_units(*element, *length),
            IrType::Named { .. } => unreachable!("underlying() already followed it"),
        }
    }

    /// Units of `n` elements of `element`, laid out end to end and with no header.
    ///
    /// The one place in the size table where an element's own size is not what an array
    /// of them costs: "`byte` | 1 on its own or as a field; an array of `n` bytes is
    /// ⌈n / 8⌉" [8.4]. It is the whole reason `byte` exists — [7.3] says so: "`byte`
    /// exists so that a buffer of bytes is a byte array and not an `int` array" — so
    /// getting it wrong costs exactly the factor of 8 the type was added for, and costs
    /// it in the one quantity [8.5.1] makes observable through `OutOfMemory`.
    ///
    /// Both array forms go through here, because the rule is about the elements and not
    /// about which kind of array holds them.
    pub fn elements_units(&self, element: TypeId, n: u64) -> u64 {
        if matches!(self.get(self.underlying(element)), IrType::Byte) {
            return n.div_ceil(8);
        }
        steps::array_units(n, self.units(element))
    }

    /// Units of the **object** a `ref array of T` of length `n` points at: `1 + n × T`,
    /// or `1 + ⌈n / 8⌉` for bytes [8.4].
    ///
    /// Not `units`, which answers for the reference and is 1. The length is not in the
    /// type, so this is what a backend calls once it knows `n`.
    pub fn ref_array_object_units(&self, element: TypeId, n: u64) -> u64 {
        1 + self.elements_units(element, n)
    }

    /// `true` for `fixed(p, s)`, which is arithmetic on limbs rather than on a word.
    ///
    /// The one place a declared type's name must *not* be followed past: a `Named` whose
    /// underlying type is `fixed` is a tagged number [7.4] and arithmetic on it is still
    /// decimal, so `underlying` is exactly right here.
    pub fn is_decimal(&self, id: TypeId) -> bool {
        matches!(self.get(self.underlying(id)), IrType::Fixed { .. })
    }

    /// `true` for `byte`, through any chain of declared types.
    ///
    /// The one scalar whose assignment carries a check: [7.3] carries byte arithmetic
    /// out "on `int` values", so a value on its way into a `byte` place has to be proved
    /// to be in 0 to 255 rather than wrapped into range.
    pub fn is_byte(&self, id: TypeId) -> bool {
        matches!(self.get(self.underlying(id)), IrType::Byte)
    }

    /// Is this `int` or `byte` — a whole number, not a `fixed`?
    ///
    /// The question [7.4] asks of every mixed operand: "an `int` acts as a `fixed` of
    /// scale 0 when mixed with fixed values", so a built-in with one of each has to tell
    /// them apart before it can decide what to convert.
    pub fn is_int_like(&self, id: TypeId) -> bool {
        matches!(self.get(self.underlying(id)), IrType::Int | IrType::Byte)
    }

    /// `true` for `tap R` and `tap array of T`: a non-owning reference [7.6].
    ///
    /// The distinction assignment turns on: a `tap` is copied, an owner is moved [3.5].
    pub fn is_tap(&self, id: TypeId) -> bool {
        matches!(
            self.get(self.underlying(id)),
            IrType::Tap(_) | IrType::TapArray(_)
        )
    }

    /// Does a value of this type occupy a slot that a release walk must look at?
    ///
    /// True for an owning reference, and for an aggregate that contains one. **False for
    /// a `tap`**, which owns nothing [7.6] — the distinction the slot map exists to
    /// record.
    pub fn owns_references(&self, id: TypeId) -> bool {
        match self.get(self.underlying(id)) {
            IrType::Ref(_) | IrType::RefArray(_) => true,
            IrType::Record { fields, .. } => fields.iter().any(|f| self.owns_references(f.ty)),
            IrType::Array { element, .. } => self.owns_references(*element),
            _ => false,
        }
    }

    /// `true` if releasing this type has to give heap storage back -- which is
    /// [`Self::owns_references`] **and** a `fixed`.
    ///
    /// A decimal is a value [7.4] but its limbs are an object (abi §11.1), so the word
    /// holding it owns storage exactly as a `ref` does. The two questions were one for
    /// as long as only frame slots asked them, because `release_owners` asks about a
    /// `fixed` slot separately -- but a *member* has only its row to say so, and a
    /// `fixed` field or element got `Plain`. A record with a `fixed` field then had a
    /// kind-0 descriptor and leaked its decimal on every scope exit.
    ///
    /// Kept apart from `owns_references` rather than folded into it, because that one
    /// also decides the IR's `owns`/`borrows` slot flags, which the verifier checks and
    /// which `release_owners` would then act on twice for the same decimal.
    pub fn owns_storage(&self, id: TypeId) -> bool {
        match self.get(self.underlying(id)) {
            IrType::Ref(_) | IrType::RefArray(_) | IrType::Fixed { .. } => true,
            IrType::Record { fields, .. } => fields.iter().any(|f| self.owns_storage(f.ty)),
            IrType::Array { element, .. } => self.owns_storage(*element),
            _ => false,
        }
    }
}

/// A structural key for interning. Includes the module and name of a `Named`, so two
/// declared types with one layout stay distinct [3.5].
fn key_of(ty: &IrType) -> String {
    match ty {
        IrType::Int => "int".to_owned(),
        IrType::Bool => "bool".to_owned(),
        IrType::Char => "char".to_owned(),
        IrType::Byte => "byte".to_owned(),
        IrType::Fixed { precision, scale } => format!("fixed({precision},{scale})"),
        // Nominal, so a forward-declared record and its definition are one entry.
        IrType::Record { module, name, .. } => format!("record {module}::{name}"),
        IrType::Array { length, element } => format!("array[{length}]of {}", element.0),
        IrType::Ref(t) => format!("ref {}", t.0),
        IrType::Tap(t) => format!("tap {}", t.0),
        IrType::RefArray(t) => format!("refarray {}", t.0),
        IrType::TapArray(t) => format!("taparray {}", t.0),
        IrType::Inbox(t) => format!("inbox {}", t.0),
        IrType::Mailbox(t) => format!("mailbox {}", t.0),
        IrType::Reply(t) => format!("reply {}", t.0),
        IrType::View(t) => format!("view {}", t.0),
        IrType::Publisher(t) => format!("publisher {}", t.0),
        IrType::Task => "task".to_owned(),
        IrType::File => "File".to_owned(),
        IrType::Listener => "Listener".to_owned(),
        IrType::Procedure {
            params,
            result,
            has_result,
        } => {
            let inner = params
                .iter()
                .map(|p| match p {
                    Some(t) => t.0.to_string(),
                    None => "?".to_owned(),
                })
                .collect::<Vec<_>>()
                .join(", ");
            match (has_result, result) {
                (true, Some(t)) => format!("proc({inner}): {}", t.0),
                (true, None) => format!("proc({inner}): ?"),
                (false, _) => format!("proc({inner})"),
            }
        }
        IrType::Named {
            module,
            name,
            underlying,
        } => format!("named {module}::{name} {}", underlying.0),
    }
}

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// An index into the program's constant pool.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct ConstId(pub u32);

/// One literal (`ir.md` §2.3).
///
/// Every operand is a place, so a literal has to reach one; `Instr::Load` and
/// `Instr::NewText` are what read these.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Constant {
    Int(i64),
    /// Sign, decimal digits most significant first, and scale — **as text**.
    ///
    /// Not as limbs: the limb radix is an implementation choice of `almc0`'s
    /// compile-time arithmetic (ADR-007, base 10⁹) and must not reach the artifact, or
    /// the two compilers would have to agree about a radix the source does not mention.
    /// The run-time radix is a third thing again (base 10¹⁸), fixed by [8.4]'s tables.
    Fixed {
        negative: bool,
        digits: String,
        scale: u32,
    },
    Bool(bool),
    Char(char),
    /// The characters of a string literal. Read only by `NewText`, which allocates:
    /// [3.4] makes a literal "a new, mutable `String` each time it is evaluated".
    Text(String),
}

/// The constant pool, in first-occurrence order (ADR-008).
#[derive(Default, Debug)]
pub struct Constants {
    entries: Vec<Constant>,
    index: BTreeMap<Constant, u32>,
}

impl Constants {
    pub fn intern(&mut self, c: Constant) -> ConstId {
        if let Some(id) = self.index.get(&c) {
            return ConstId(*id);
        }
        let id = u32::try_from(self.entries.len()).expect("a program has fewer than 2^32 literals");
        self.entries.push(c.clone());
        self.index.insert(c, id);
        ConstId(id)
    }

    pub fn get(&self, id: ConstId) -> &Constant {
        &self.entries[id.0 as usize]
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (ConstId, &Constant)> {
        self.entries
            .iter()
            .enumerate()
            .map(|(i, c)| (ConstId(i as u32), c))
    }
}

// ---------------------------------------------------------------------------
// Places
// ---------------------------------------------------------------------------

/// How a reference was reached, which decides the step charge and the check.
///
/// Two variants rather than one instruction with a flag, because [8.4] charges a step
/// for "reaching a field or element through a `tap`" and nothing for a `ref`: the cost
/// has to be visible to the verifier without consulting the operand's type.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Through {
    /// A borrow or an owner: cannot be stale, so no generation check and no charge.
    Ref,
    /// A tap: one step, and a generation compare [7.6], [8.4].
    Tap,
}

/// An operand. Every operand is a place (`ir.md` §3): there are no registers and no
/// value stack, which is what makes [7.2]'s aliasing representable — a write through an
/// alias is a write to the place both names.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Place {
    /// A frame slot: a parameter, a local, or a temporary.
    Slot(u32),
    /// A place computed earlier in this procedure by `Field`, `Elem` or `Shared`.
    Computed(u32),
}

// ---------------------------------------------------------------------------
// Instructions
// ---------------------------------------------------------------------------

/// A block label within one procedure.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Label(pub u32);

/// An index into a procedure's site table: site index → snippet text (`ir.md` §6).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Site(pub u32);

/// What a run-time charge depends on, when the constant is not known at compile time
/// (ADR-005).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DynCost {}

/// The short name a charge prints its step-table row under.
///
/// Short, because every charged statement prints one: the textual form is for reading a
/// procedure, and `charge 1 stmt` beside `charge 1 tap` is the distinction worth seeing.
fn event_text(e: steps::Event) -> &'static str {
    match e {
        steps::Event::Statement => "stmt",
        steps::Event::Condition => "cond",
        steps::Event::ProcedureEntry => "entry",
        steps::Event::FrameUnwind => "unwind",
        steps::Event::FixedAddSub => "fixedadd",
        steps::Event::FixedMulDiv => "fixedmul",
        steps::Event::CopyPrice => "copy",
        steps::Event::Spawn => "spawn",
        steps::Event::Publish => "publish",
        steps::Event::TaskOperation => "task",
        steps::Event::Release => "release",
        steps::Event::TapReach => "tap",
        steps::Event::TapConvert => "borrow",
    }
}

/// One argument of an [`Instr::Spawn`], as abi §12.4 lays it out.
///
/// `word` is a place of the caller's, read at the call, and `kind` says what the runtime
/// does with it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SpawnArg {
    pub word: Place,
    pub kind: SpawnKind,
}

/// What a `spawn` argument's word is [8.1].
///
/// [8.1] divides them three ways and the runtime has to tell them apart: "Plain data is
/// copied as a message is copied (8.2), and `reply` and `view` values are copied by
/// identity"; and separately, "a `mailbox` argument names a task and makes the new task a
/// holder of it (8.10)". A mailbox and an `int` are both one word passed through, so the
/// kind is what distinguishes them -- without it the runtime would have to guess which
/// words were handles, and the holder graph [8.10] is built from exactly those.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SpawnKind {
    /// A scalar, a `reply` or a `view`: the word is its own identity.
    Word,
    /// A `mailbox of R`: a word, and the new task becomes a holder of the task it names.
    Mailbox,
    /// A `ref R`: the graph is copied through this descriptor.
    Graph(TypeId),
    /// A `view of R`: one word, copied by identity, and the new task becomes a holder of
    /// the view [8.12].
    ///
    /// A `Word` with one thing recorded, exactly as `Mailbox` is: clause (d) charges "the
    /// set of tasks that were given it, by a message or a `spawn` argument", so the runtime
    /// has to be able to tell this word from an `int`.
    ViewWord,
    /// A `File`, a `Listener` or a `publisher of R`: one word, and the sender's place is
    /// cleared [8.1], [8.12].
    ///
    /// A word like `Word`, and a *move* rather than a copy: "A `File`, `Listener` or
    /// `publisher` argument must be a variable. It is **moved**: the variable becomes
    /// `nil` when the call succeeds." So the runtime does the clearing, not the caller --
    /// "when the call succeeds" is a condition only the runtime can test, and a `spawn`
    /// that raised after the caller had emptied its variable would have lost the file.
    Moved,
}

/// One IR instruction (`ir.md` §3).
///
/// Three-address: a result place and operand places. The variants are grouped as
/// `ir.md` groups them, and the order of the groups is the order of the opcodes.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Instr {
    // §3.1 Places ----------------------------------------------------------
    /// `dst` names field `index` of the object `base` refers to.
    Field {
        dst: u32,
        base: Place,
        index: u32,
        through: Through,
        site: Site,
    },
    /// `dst` names element `index` of `base`, after a bounds check (`IndexRange`).
    Elem {
        dst: u32,
        base: Place,
        index: Place,
        through: Through,
        site: Site,
    },
    /// `dst` names module `module`'s `index`-th `share` value [4.2]. Read-only: a write
    /// raises `ReadOnly`.
    Shared {
        dst: u32,
        module: String,
        index: u32,
    },

    // §3.2 Constants and data movement -------------------------------------
    /// Put a constant in a place. Free, and allocates nothing.
    Load {
        dst: Place,
        constant: ConstId,
    },
    /// Allocate a fresh `String` holding a `Constant::Text`'s characters.
    ///
    /// A different instruction from `Load` because it is a different event: [3.4] makes
    /// a string literal "a new, mutable `String` each time it is evaluated", so this
    /// allocates, adds units to the live size, is charged the copy price of what it
    /// creates, and can raise `OutOfMemory` [8.4], [8.5.1].
    NewText {
        dst: Place,
        constant: ConstId,
        site: Site,
    },
    /// Value copy: numbers, `bool`, `char`, records and fixed-length arrays [3.5].
    Copy {
        dst: Place,
        src: Place,
    },
    /// Owner to owner: transfer, then set `src` to `nil` [7.6].
    Move {
        dst: Place,
        src: Place,
    },
    /// Take a tap: record the object and its generation [7.6].
    Taken {
        dst: Place,
        src: Place,
    },
    /// Tap to borrow: check `src`'s generation and put the reference in `dst`.
    ///
    /// The inverse of `taken`, and the only instruction that can raise `StaleTap`
    /// without a dereference. It exists because the parameter position is non-owning in
    /// both directions (A-010): a `tap R` argument given to a `ref R` parameter is
    /// checked once, here, and the callee then dereferences a borrow for free — which is
    /// the whole point, since charging per dereference would make read-only work on a
    /// borrowed string cost a step per character.
    Borrow {
        dst: Place,
        src: Place,
        site: Site,
    },
    Nil {
        dst: Place,
    },
    /// Release what `place` owns, depth first in field and index order, and leave
    /// `place` `nil`; one step per object [8.4], [7.6].
    ///
    /// Emptying the place makes release idempotent, which lowering relies on: the
    /// release of a statement's owning temporaries runs on whichever path reaches the
    /// end of the statement, and a short-circuit `and` leaves one branch's temporary
    /// unwritten. Without it, a second pass through that block would free twice.
    Release {
        place: Place,
        site: Site,
    },

    // §3.3 Arithmetic and comparison ---------------------------------------
    /// Checked `int`/`byte` arithmetic; `Div`/`Mod` are Euclidean [7.3]. Free [8.4].
    Int {
        op: IntOp,
        dst: Place,
        left: Place,
        right: Place,
        site: Site,
    },
    IntNeg {
        dst: Place,
        src: Place,
        site: Site,
    },
    /// Exact `fixed` arithmetic, charged by limb count [8.4].
    ///
    /// Add, subtract and multiply only. [7.4] makes all three exact — "addition and
    /// subtraction are exact, with the larger of the two scales", "multiplication is
    /// exact, and the scales add" — so none of them can lose a digit, none is a rounding
    /// step, and none needs a target scale. Division is [`Instr::DecDiv`], which is a
    /// different instruction for exactly those reasons.
    Dec {
        op: DecOp,
        dst: Place,
        left: Place,
        right: Place,
        site: Site,
    },
    /// `fixed` division: the quotient at `scale`, which **is** a rounding step [7.4].
    ///
    /// The only inexact decimal operation, and the only one that can raise
    /// `LostPrecision`. `scale` is carried rather than derived from the operands because
    /// it is not always their sum: under single rounding [7.4] a division that is the
    /// whole right-hand side of a `rounded` assignment is "rounded once, to the smaller
    /// of its own scale and the destination's scale, so the assignment loses nothing
    /// more", and nothing in the operands says which case this is.
    ///
    /// `mode` absent means this is a **rounding step**, which raises `LostPrecision`
    /// unless the statement said `rounded`; a mode is what `divide(a, b, k, mode)` names
    /// [9.5], and "a call with a mode rounds as the mode says, never raises
    /// `LostPrecision`, and is not affected by `rounded`" [7.4]. The `/` operator never
    /// carries one. The field is spelled exactly as [`Instr::Rescale`]'s, because the two
    /// are the program's two rounding instructions and a reader of one should not have to
    /// learn a second convention.
    ///
    /// `rounded` says the statement said `rounded`, so digits are rounded half away from
    /// zero instead of raising.
    DecDiv {
        dst: Place,
        left: Place,
        right: Place,
        scale: u32,
        mode: Option<RoundMode>,
        rounded: bool,
        site: Site,
    },
    DecNeg {
        dst: Place,
        src: Place,
    },
    /// The one rounding instruction: `divide`, `rescale`, and the implicit rescale at an
    /// assignment [7.4]. `mode` absent means this is a **rounding step**, which raises
    /// `LostPrecision` unless the statement said `rounded`.
    Rescale {
        dst: Place,
        src: Place,
        scale: u32,
        mode: Option<RoundMode>,
        rounded: bool,
        site: Site,
    },
    /// A scale-0 `fixed` into an `int` word, or `Overflow` [7.4].
    ///
    /// "There are no conversion procedures. An `int` mixes with `fixed` values as a
    /// scale-0 `fixed`, and a `fixed` is assigned to an `int` under the assignment rule
    /// above." The other direction is `Dec`, which makes a decimal out of a word; this is
    /// the way back, and the two together are what "no conversion procedures" rests on --
    /// the conversion is in the assignment, so it has to be an instruction.
    ///
    /// Takes a **scale-0** source. A `fixed` of any other scale reaches an `int` through a
    /// `Rescale` to scale 0 first, because losing the fractional digits is a rounding step
    /// [7.4] and `Rescale` is the instruction that charges and checks one. Splitting it
    /// this way is what keeps `rounded` meaning one thing: the rescale reads it, and this
    /// instruction has nothing left to round.
    ToInt {
        dst: Place,
        src: Place,
        site: Site,
    },
    Compare {
        op: CmpOp,
        dst: Place,
        left: Place,
        right: Place,
    },
    /// `~`: reference or tap identity. True or false only, so it leaks no identity
    /// [8.5.3].
    Same {
        dst: Place,
        left: Place,
        right: Place,
    },
    Not {
        dst: Place,
        src: Place,
    },
    /// The range check that makes a `byte` assignment raise rather than wrap [7.3].
    ByteCheck {
        place: Place,
        site: Site,
    },

    // §3.4 Allocation ------------------------------------------------------
    New {
        dst: Place,
        ty: TypeId,
        site: Site,
    },
    NewArray {
        dst: Place,
        element: TypeId,
        length: Place,
        site: Site,
    },

    // §3.5 Control ---------------------------------------------------------
    Br {
        to: Label,
    },
    BrIf {
        cond: Place,
        then_to: Label,
        else_to: Label,
    },
    /// A named procedure. `dst` is `None` for a procedure with no result, or for one
    /// whose result the statement discarded with `void` [5].
    Call {
        dst: Option<Place>,
        module: String,
        name: String,
        args: Vec<Place>,
        site: Site,
    },
    /// Through a procedure parameter [7.2].
    CallP {
        dst: Option<Place>,
        callee: Place,
        args: Vec<Place>,
        site: Site,
    },
    /// `spawn(body, args...)` [8.1]: start a task, bind its parameters, return its handle.
    ///
    /// A `spawn` with no arguments is an ordinary call to `std::spawn`, and stays one. This
    /// instruction exists for the arguments, which the calling convention cannot carry:
    /// each copied one needs its own descriptor (abi §13), as a `send` needs the one for
    /// its message type, and a call's argument list has room for places only. The runtime
    /// also cannot bind the parameters itself -- it would have to call a signature it
    /// learns at run time -- so the backend synthesizes a thunk of one fixed shape per
    /// body, which is the other thing only the backend can write (abi §12.4).
    ///
    /// `kinds` says, per argument, what the runtime does with the word: a plain word is
    /// passed through, and a message word is the root of a graph copied as [8.2] copies a
    /// message. A `ty` is present exactly for the message kind.
    ///
    /// The step charge is split, as [8.4]'s "1 plus the copy price of the copied arguments"
    /// is: the 1 is charged at the call site, where it is known, and the copy price by the
    /// runtime, which is where the object count exists (ADR-006).
    Spawn {
        dst: Place,
        module: String,
        name: String,
        /// True when the body's first parameter is an `inbox of R`, which the runtime binds
        /// to the task's own queue rather than to an argument [8.1].
        inbox: bool,
        args: Vec<SpawnArg>,
        site: Site,
    },
    /// `send(mb, m)` [8.2]: copy the graph at `message` into the queue `target` names.
    ///
    /// An instruction of its own, where `spawn` and `sync` are ordinary calls, because this
    /// one carries something the calling convention cannot: `ty` is the message type `R`,
    /// which the *queue's* type names and neither argument's does. The backend turns it
    /// into the descriptor of abi §13, which is the only run-time account of which words of
    /// an object are references — and the copy and the release have to agree about that or
    /// a graph is freed in a shape it was not built in.
    ///
    /// The step charge is the runtime's: [8.4] prices a `send` at "the copy price of the
    /// objects copied", and that count does not exist until the walk is done, exactly as
    /// for a release (ADR-006).
    Send {
        target: Place,
        message: Place,
        ty: TypeId,
        /// `answer(r, m)` rather than `send(mb, m)` [8.2]: the target is a `reply of R` and
        /// one of its answers is used up. One instruction, because [8.2] defines the one in
        /// terms of the other -- "sends the message `m` to the task that made the reply, as
        /// `send` does" -- and [8.3] step 5 appends both in one order.
        reply: bool,
        site: Site,
    },
    /// `publish(pub, root)` [8.12]: take a snapshot, to become visible at [8.3] step 6.
    ///
    /// An instruction and not a `Call` for the reason `Send` is one: the snapshot is the
    /// same walk as a message copy, so it carries the published type, which a call's
    /// argument list cannot. The step charge is the runtime's too -- [8.12] prices
    /// `publish` "as a copy of the graph", a count that does not exist until the walk is
    /// done.
    Publish {
        publisher: Place,
        root: Place,
        ty: TypeId,
        site: Site,
    },
    /// `receive(inbox, m)` [8.2]: take the oldest receivable message, or answer false.
    ///
    /// `ty` is here for a second reason as well as the walk: `into` is an owning place, so
    /// [7.6] releases what it held — but only when there is a message to assign, which is
    /// what `dst` reports. Releasing around the instruction would mean freeing the
    /// caller's previous message on a receive that found nothing, or branching on the
    /// result to decide whether to.
    Receive {
        dst: Place,
        inbox: Place,
        into: Place,
        ty: TypeId,
        /// `await` rather than `receive`: "if no message is receivable it blocks the task
        /// until the first round in which one is" [8.2]. One instruction and not two,
        /// because everything else about them is the same sentence -- and the backend
        /// reaches a different entry point, so nothing downstream has to branch on it.
        wait: bool,
        site: Site,
    },
    /// The code address of a named procedure, in a place of `Procedure` type.
    ///
    /// The only way to make one [7.2]: "a procedure parameter ... can be passed to other
    /// procedures. It cannot be assigned or stored", so an address is produced at the
    /// argument that gives it and consumed by the call that receives it, and never
    /// reaches a field, an element or a variable.
    ProcOf {
        dst: Place,
        module: String,
        name: String,
    },
    Ret {
        value: Option<Place>,
    },

    // §3.6 Exceptions ------------------------------------------------------
    TryEnter {
        region: u32,
    },
    TryLeave {
        region: u32,
    },
    Raise {
        module: String,
        name: String,
        site: Site,
    },
    /// Bare `raise` in a handler: keeps the original report record [5.1], amendment
    /// A-003.
    Reraise,
    /// Read the pending-exception status, which is how a call reports a failure
    /// (ADR-006).
    Status {
        dst: Place,
    },

    // §3.7 Deferred calls --------------------------------------------------
    /// Build a `defer` record: a closed list of places and pre-evaluated temporaries,
    /// not a closure, which the language does not have [1], [5.1].
    DeferRec {
        record: u32,
        module: String,
        name: String,
        args: Vec<Place>,
        site: Site,
    },

    // §3.8 Accounting ------------------------------------------------------
    /// A constant number of steps, for the row of [8.4] named by `event`.
    ///
    /// One site per event, never coalesced (ADR-005). The event is carried because the
    /// step *total* is not what determinism rests on: it rests on where the total crosses
    /// zero, and a charge attributed to the wrong row has the right total and the wrong
    /// yield point.
    Charge {
        steps: u64,
        event: steps::Event,
    },
    /// A cost the step table prices at run time, over the operands it names.
    ///
    /// What the operands mean is fixed per row, and the row is in the instruction, so a
    /// charge says what it costs without anything else having to be read:
    ///
    /// | Row | `operand` | `right` |
    /// |---|---|---|
    /// | releasing one object | the place whose graph is walked | — |
    /// | `new`, where the length is computed | the length, an `int` | — |
    /// | `fixed` add or subtract | the left operand | the right operand |
    /// | `fixed` multiply or divide | the left operand | the right operand |
    ///
    /// Both operands, for the two `fixed` rows, because [8.4] prices them over *both*:
    /// "the limb count of the larger operand" and "the product of the operands' limb
    /// counts". It carried only the left one until a reviewer pointed out that anyone
    /// writing a cost calculator from this doc alone would price every multiply by the
    /// left operand twice. Recovering the right one from the instruction on the next
    /// line would have worked — the verifier does require them adjacent — but a charge
    /// that cannot be read on its own is a charge two compilers can disagree about.
    ///
    /// The verifier checks that these *are* the operands of the instruction being paid
    /// for, which is what makes the table above a rule rather than a convention.
    ChargeDyn {
        event: steps::Event,
        operand: Place,
        /// The second operand, for the rows priced over two.
        right: Option<Place>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IntOp {
    Add,
    Sub,
    Mul,
    /// Euclidean [7.3].
    Div,
    /// Euclidean [7.3].
    Mod,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DecOp {
    Add,
    Sub,
    Mul,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CmpOp {
    /// `=`, on one type only [7.1].
    Eq,
    /// `<`. `>` is `Lt` with the operands swapped.
    Lt,
    /// `<=`. `>=` is `Le` with the operands swapped.
    Le,
}

/// The six modes of [7.4].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RoundMode {
    HalfAway,
    HalfEven,
    Down,
    Up,
    Floor,
    Ceiling,
}

impl RoundMode {
    /// The mode as one byte of the artifact: 0 is "no mode", which [7.4] makes a
    /// *rounding step*, and the six modes are 1 upward in the order [7.4] lists them.
    /// Both rounding instructions encode their mode this way (`ir.md` §3.9).
    pub const fn tag(mode: Option<Self>) -> u8 {
        match mode {
            None => 0,
            Some(RoundMode::HalfAway) => 1,
            Some(RoundMode::HalfEven) => 2,
            Some(RoundMode::Down) => 3,
            Some(RoundMode::Up) => 4,
            Some(RoundMode::Floor) => 5,
            Some(RoundMode::Ceiling) => 6,
        }
    }

    /// The inverse of [`RoundMode::tag`]; `None` for a byte that names no mode, which
    /// the reader reports rather than guessing at.
    pub const fn from_tag(tag: u8) -> Option<Option<Self>> {
        match tag {
            0 => Some(None),
            1 => Some(Some(RoundMode::HalfAway)),
            2 => Some(Some(RoundMode::HalfEven)),
            3 => Some(Some(RoundMode::Down)),
            4 => Some(Some(RoundMode::Up)),
            5 => Some(Some(RoundMode::Floor)),
            6 => Some(Some(RoundMode::Ceiling)),
            _ => None,
        }
    }

    /// The name as [9.5] writes it, which is also how the textual IR prints it.
    pub const fn name(self) -> &'static str {
        match self {
            RoundMode::HalfAway => "RoundHalfAway",
            RoundMode::HalfEven => "RoundHalfEven",
            RoundMode::Down => "RoundDown",
            RoundMode::Up => "RoundUp",
            RoundMode::Floor => "RoundFloor",
            RoundMode::Ceiling => "RoundCeiling",
        }
    }
}

// ---------------------------------------------------------------------------
// Procedures, frames and modules
// ---------------------------------------------------------------------------

/// One slot of a procedure's frame.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Slot {
    pub ty: TypeId,
    /// Whether a release walk must look at this slot: true for an owner or an aggregate
    /// holding one, false for a `tap` or a borrow [7.6]. This is the **slot map** of
    /// `ir.md` §4, stored per slot rather than as a bitmap so that the verifier can
    /// check it against the slot's type.
    pub owns: bool,
    /// `true` for a slot that holds owning references it does **not** own.
    ///
    /// Exactly the slots for which `owns_references` is true and `owns` is false: a `ref`
    /// parameter [7.2], and the temporary a converted argument goes into, since a `tap R`
    /// given to a `ref R` parameter becomes a borrow at the call (A-010) that names the
    /// caller's object. Not set on an `int` parameter, which has no reference to borrow,
    /// nor on a `tap`, which owns nothing in the first place.
    ///
    /// The third state the slot map needs. Without it `owns` could only be read as
    /// "holds references and is not a parameter", and a borrowing temporary — neither a
    /// parameter nor an owner — would have to be mislabelled: as a parameter it breaks
    /// the frame layout, as an owner it makes the release walk free the caller's object.
    pub borrows: bool,
    /// `true` for a parameter of this procedure. Exactly the first `params` slots.
    pub parameter: bool,
}

/// A handler of one `try` region [5.2].
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Handler {
    /// The exceptions it names, module-qualified. **Empty means the nameless handler**,
    /// which [5.2] requires to be last.
    pub exceptions: Vec<(String, String)>,
    pub to: Label,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Region {
    pub handlers: Vec<Handler>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Block {
    pub label: Label,
    pub instrs: Vec<Instr>,
}

/// One procedure.
///
/// The site table and the snippet strings are here rather than in a span table because
/// [7.5] needs the *source text* at run time, when the source file is absent and its
/// host path is forbidden in the artifact (`ir.md` §6.1, ADR-008).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Procedure {
    pub module: String,
    pub name: String,
    /// Parameters first, then locals, then temporaries. A parameter is a place [7.2].
    pub slots: Vec<Slot>,
    pub params: u32,
    pub result: Option<TypeId>,
    /// Place registers used by `Field`, `Elem` and `Shared`.
    pub places: u32,
    pub blocks: Vec<Block>,
    pub regions: Vec<Region>,
    /// `defer` records, one per `defer` statement, which bounds the frame [5.1].
    pub defers: u32,
    /// Site index → snippet text (`ir.md` §6.2): the source text of the span, comments
    /// removed, whitespace runs collapsed to one space, trimmed.
    pub sites: Vec<String>,
}

impl Procedure {
    /// The frame's storage in units, which [8.5.1] counts into the live size on entry
    /// and subtracts on leaving.
    pub fn frame_units(&self, types: &Types) -> u64 {
        self.slots
            .iter()
            .map(|s| types.units(s.ty))
            .fold(0u64, u64::saturating_add)
    }
}

/// One module's `share` declaration [4.2].
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Share {
    pub name: String,
    pub ty: TypeId,
    /// The initializer, lowered as a procedure body that runs in pseudo-task 0 before
    /// round 1, in declaration order, imports first [4.2].
    pub init: Procedure,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Module {
    pub name: String,
    pub shares: Vec<Share>,
    pub procedures: Vec<Procedure>,
    /// Exceptions this module declares [4.1], needed by the report because the names are
    /// absent at run time (`ir.md` §6.1).
    pub exceptions: Vec<String>,
}

/// A whole program.
///
/// Module order is the deterministic `share`-init traversal of [4.2] — depth-first over
/// the import graph — which the language already defines, so it is not a choice this
/// format makes (ADR-008).
#[derive(Debug)]
pub struct Program {
    pub types: Types,
    pub constants: Constants,
    pub modules: Vec<Module>,
    /// The main module's name. Its `start` is the entry point [9.1].
    pub main: String,
    /// The option set, whose canonical form is part of the program's identity [8.4],
    /// [8.9]. `almbe` bakes it into the binary as a data section, which is where `almrt`
    /// reads its limits from: the generated program takes no switch of its own.
    pub options: crate::options::Options,
}

// ---------------------------------------------------------------------------
// The textual form
// ---------------------------------------------------------------------------

/// Write the textual IR.
///
/// For debugging and for golden tests. **Only the binary form is compared** by the
/// fixpoint test (`ir.md` §7), but this one is still written as a function of the
/// program alone, because a golden test that drifted with the host would be worse than
/// no golden test.
pub fn text(program: &Program) -> String {
    let mut out = String::new();
    let mut w = Writer { out: &mut out };
    w.program(program);
    out
}

struct Writer<'a> {
    out: &'a mut String,
}

impl Writer<'_> {
    fn line(&mut self, depth: usize, text: &str) {
        for _ in 0..depth {
            self.out.push_str("  ");
        }
        self.out.push_str(text);
        self.out.push('\n');
    }

    fn program(&mut self, p: &Program) {
        self.line(0, &format!("program main={}", p.main));
        self.line(0, &format!("options {}", p.options.identity()));
        self.line(0, "types");
        for (id, ty) in p.types.iter() {
            self.line(1, &format!("{} {}", id.0, type_text(ty)));
        }
        self.line(0, "constants");
        for (id, c) in p.constants.iter() {
            self.line(1, &format!("{} {}", id.0, constant_text(c)));
        }
        for m in &p.modules {
            self.line(0, &format!("module {}", m.name));
            for e in &m.exceptions {
                self.line(1, &format!("exception {e}"));
            }
            for s in &m.shares {
                self.line(1, &format!("share {} : {}", s.name, s.ty.0));
                self.procedure(2, &s.init);
            }
            for proc in &m.procedures {
                self.procedure(1, proc);
            }
        }
    }

    fn procedure(&mut self, depth: usize, p: &Procedure) {
        let result = p.result.map_or_else(|| "-".to_owned(), |t| t.0.to_string());
        self.line(
            depth,
            &format!(
                "proc {}::{} params={} result={} places={} defers={}",
                p.module, p.name, p.params, result, p.places, p.defers
            ),
        );
        for (i, s) in p.slots.iter().enumerate() {
            let mut flags = String::new();
            if s.parameter {
                flags.push_str(" param");
            }
            if s.borrows && !s.parameter {
                flags.push_str(" borrows");
            }
            if s.owns {
                flags.push_str(" owns");
            }
            self.line(depth + 1, &format!("slot {i} : {}{flags}", s.ty.0));
        }
        for (i, r) in p.regions.iter().enumerate() {
            self.line(depth + 1, &format!("region {i}"));
            for h in &r.handlers {
                let names: Vec<String> = h
                    .exceptions
                    .iter()
                    .map(|(m, n)| format!("{m}::{n}"))
                    .collect();
                let names = if names.is_empty() {
                    "*".to_owned()
                } else {
                    names.join(",")
                };
                self.line(depth + 2, &format!("catch {names} -> L{}", h.to.0));
            }
        }
        for (i, text) in p.sites.iter().enumerate() {
            self.line(depth + 1, &format!("site {i} {text:?}"));
        }
        for b in &p.blocks {
            self.line(depth + 1, &format!("L{}:", b.label.0));
            for instr in &b.instrs {
                self.line(depth + 2, &instr_text(instr));
            }
        }
    }
}

fn type_text(ty: &IrType) -> String {
    match ty {
        IrType::Record {
            module,
            name,
            fields,
        } => {
            let fs: Vec<String> = fields
                .iter()
                .map(|f| format!("{}:{}@{}", f.name, f.ty.0, f.offset))
                .collect();
            format!("record {module}::{name} {{ {} }}", fs.join(", "))
        }
        other => key_of(other),
    }
}

fn constant_text(c: &Constant) -> String {
    match c {
        Constant::Int(v) => format!("int {v}"),
        Constant::Fixed {
            negative,
            digits,
            scale,
        } => format!(
            "fixed {}{digits} scale {scale}",
            if *negative { "-" } else { "" }
        ),
        Constant::Bool(v) => format!("bool {v}"),
        // The code point, not the character: a snippet is text and a constant is data,
        // and printing the character would make the textual form depend on the reader's
        // font rather than only on the program.
        Constant::Char(v) => format!("char {}", u32::from(*v)),
        Constant::Text(v) => format!("text {v:?}"),
    }
}

fn place_text(p: Place) -> String {
    match p {
        Place::Slot(n) => format!("s{n}"),
        Place::Computed(n) => format!("p{n}"),
    }
}

fn places_text(ps: &[Place]) -> String {
    ps.iter()
        .map(|p| place_text(*p))
        .collect::<Vec<_>>()
        .join(", ")
}

fn through_text(t: Through) -> &'static str {
    match t {
        Through::Ref => "ref",
        Through::Tap => "tap",
    }
}

pub fn instr_text(i: &Instr) -> String {
    match i {
        Instr::Field {
            dst,
            base,
            index,
            through,
            site,
        } => format!(
            "p{dst} = field {} {index} {} @{}",
            place_text(*base),
            through_text(*through),
            site.0
        ),
        Instr::Elem {
            dst,
            base,
            index,
            through,
            site,
        } => format!(
            "p{dst} = elem {} {} {} @{}",
            place_text(*base),
            place_text(*index),
            through_text(*through),
            site.0
        ),
        Instr::Shared { dst, module, index } => format!("p{dst} = shared {module} {index}"),
        Instr::Load { dst, constant } => format!("load {} k{}", place_text(*dst), constant.0),
        Instr::NewText {
            dst,
            constant,
            site,
        } => format!("newtext {} k{} @{}", place_text(*dst), constant.0, site.0),
        Instr::Copy { dst, src } => format!("copy {} {}", place_text(*dst), place_text(*src)),
        Instr::Move { dst, src } => format!("move {} {}", place_text(*dst), place_text(*src)),
        Instr::Taken { dst, src } => format!("taken {} {}", place_text(*dst), place_text(*src)),
        Instr::Borrow { dst, src, site } => format!(
            "borrow {} {} @{}",
            place_text(*dst),
            place_text(*src),
            site.0
        ),
        Instr::Nil { dst } => format!("nil {}", place_text(*dst)),
        Instr::Release { place, site } => format!("release {} @{}", place_text(*place), site.0),
        Instr::Spawn {
            dst,
            module,
            name,
            inbox,
            args,
            site,
        } => format!(
            "{} = spawn {module}::{name}{} ({}) @{}",
            place_text(*dst),
            if *inbox { " inbox" } else { "" },
            args.iter()
                .map(|a| match a.kind {
                    SpawnKind::Graph(ty) => format!("{} : t{}", place_text(a.word), ty.0),
                    SpawnKind::Mailbox => format!("{} link", place_text(a.word)),
                    SpawnKind::Word => place_text(a.word),
                    SpawnKind::Moved => format!("{} moved", place_text(a.word)),
                    SpawnKind::ViewWord => format!("{} view", place_text(a.word)),
                })
                .collect::<Vec<_>>()
                .join(", "),
            site.0
        ),
        Instr::Publish {
            publisher,
            root,
            ty,
            site,
        } => format!(
            "publish {}, {} : t{} @{}",
            place_text(*publisher),
            place_text(*root),
            ty.0,
            site.0
        ),
        Instr::Send {
            target,
            message,
            ty,
            reply,
            site,
        } => format!(
            "{} {}, {} : t{} @{}",
            if *reply { "answer" } else { "send" },
            place_text(*target),
            place_text(*message),
            ty.0,
            site.0
        ),
        Instr::Receive {
            dst,
            inbox,
            into,
            ty,
            wait,
            site,
        } => format!(
            "{} = {} {}, {} : t{} @{}",
            place_text(*dst),
            if *wait { "await" } else { "receive" },
            place_text(*inbox),
            place_text(*into),
            ty.0,
            site.0
        ),
        Instr::Int {
            op,
            dst,
            left,
            right,
            site,
        } => format!(
            "{} {} {} {} @{}",
            int_op_text(*op),
            place_text(*dst),
            place_text(*left),
            place_text(*right),
            site.0
        ),
        Instr::IntNeg { dst, src, site } => {
            format!("ineg {} {} @{}", place_text(*dst), place_text(*src), site.0)
        }
        Instr::Dec {
            op,
            dst,
            left,
            right,
            site,
        } => format!(
            "{} {} {} {} @{}",
            dec_op_text(*op),
            place_text(*dst),
            place_text(*left),
            place_text(*right),
            site.0
        ),
        Instr::DecDiv {
            dst,
            left,
            right,
            scale,
            mode,
            rounded,
            site,
        } => format!(
            "ddiv {} {} {} scale={scale} {} {} @{}",
            place_text(*dst),
            place_text(*left),
            place_text(*right),
            mode.map_or("-", RoundMode::name),
            // Spelled as `rescale` spells it, not as an optional word: the two rounding
            // instructions carry the same two fields and a reader should not have to
            // learn that a missing word means `exact` in one of them.
            if *rounded { "rounded" } else { "exact" },
            site.0
        ),
        Instr::DecNeg { dst, src } => format!("dneg {} {}", place_text(*dst), place_text(*src)),
        Instr::Rescale {
            dst,
            src,
            scale,
            mode,
            rounded,
            site,
        } => format!(
            "rescale {} {} scale={scale} {} {} @{}",
            place_text(*dst),
            place_text(*src),
            mode.map_or("-", RoundMode::name),
            if *rounded { "rounded" } else { "exact" },
            site.0
        ),
        Instr::ToInt { dst, src, site } => format!(
            "toint {} {} @{}",
            place_text(*dst),
            place_text(*src),
            site.0
        ),
        Instr::Compare {
            op,
            dst,
            left,
            right,
        } => format!(
            "{} {} {} {}",
            cmp_op_text(*op),
            place_text(*dst),
            place_text(*left),
            place_text(*right)
        ),
        Instr::Same { dst, left, right } => format!(
            "same {} {} {}",
            place_text(*dst),
            place_text(*left),
            place_text(*right)
        ),
        Instr::Not { dst, src } => format!("not {} {}", place_text(*dst), place_text(*src)),
        Instr::ByteCheck { place, site } => {
            format!("bytecheck {} @{}", place_text(*place), site.0)
        }
        Instr::New { dst, ty, site } => {
            format!("new {} {} @{}", place_text(*dst), ty.0, site.0)
        }
        Instr::NewArray {
            dst,
            element,
            length,
            site,
        } => format!(
            "newarray {} {} {} @{}",
            place_text(*dst),
            element.0,
            place_text(*length),
            site.0
        ),
        Instr::Br { to } => format!("br L{}", to.0),
        Instr::BrIf {
            cond,
            then_to,
            else_to,
        } => format!("brif {} L{} L{}", place_text(*cond), then_to.0, else_to.0),
        Instr::Call {
            dst,
            module,
            name,
            args,
            site,
        } => format!(
            "{}call {module}::{name}({}) @{}",
            dst.map_or_else(String::new, |d| format!("{} = ", place_text(d))),
            places_text(args),
            site.0
        ),
        Instr::ProcOf { dst, module, name } => {
            format!("procof {} {module}::{name}", place_text(*dst))
        }
        Instr::CallP {
            dst,
            callee,
            args,
            site,
        } => format!(
            "{}callp {}({}) @{}",
            dst.map_or_else(String::new, |d| format!("{} = ", place_text(d))),
            place_text(*callee),
            places_text(args),
            site.0
        ),
        Instr::Ret { value } => match value {
            Some(v) => format!("ret {}", place_text(*v)),
            None => "ret".to_owned(),
        },
        Instr::TryEnter { region } => format!("tryenter {region}"),
        Instr::TryLeave { region } => format!("tryleave {region}"),
        Instr::Raise { module, name, site } => format!("raise {module}::{name} @{}", site.0),
        Instr::Reraise => "reraise".to_owned(),
        Instr::Status { dst } => format!("status {}", place_text(*dst)),
        Instr::DeferRec {
            record,
            module,
            name,
            args,
            site,
        } => format!(
            "deferrec {record} {module}::{name}({}) @{}",
            places_text(args),
            site.0
        ),
        Instr::Charge { steps, event } => format!("charge {steps} {}", event_text(*event)),
        Instr::ChargeDyn {
            event,
            operand,
            right,
        } => match right {
            Some(r) => format!(
                "chargedyn {} {} {}",
                event_text(*event),
                place_text(*operand),
                place_text(*r)
            ),
            None => format!("chargedyn {} {}", event_text(*event), place_text(*operand)),
        },
    }
}

const fn int_op_text(op: IntOp) -> &'static str {
    match op {
        IntOp::Add => "iadd",
        IntOp::Sub => "isub",
        IntOp::Mul => "imul",
        IntOp::Div => "idiv",
        IntOp::Mod => "imod",
    }
}

const fn dec_op_text(op: DecOp) -> &'static str {
    match op {
        DecOp::Add => "dadd",
        DecOp::Sub => "dsub",
        DecOp::Mul => "dmul",
    }
}

const fn cmp_op_text(op: CmpOp) -> &'static str {
    match op {
        CmpOp::Eq => "eq",
        CmpOp::Lt => "lt",
        CmpOp::Le => "le",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A type table with the scalars, for brevity in the tests below.
    fn scalars() -> (Types, TypeId, TypeId) {
        let mut t = Types::default();
        let int = t.intern(IrType::Int);
        let byte = t.intern(IrType::Byte);
        (t, int, byte)
    }

    #[test]
    fn the_table_is_in_first_occurrence_order_and_interns() {
        let mut t = Types::default();
        let int = t.intern(IrType::Int);
        let b = t.intern(IrType::Bool);
        let int_again = t.intern(IrType::Int);
        // Interned, not appended twice.
        assert_eq!(int, int_again);
        // Appended in the order seen, not sorted: `int` was seen first (ADR-008).
        assert_eq!((int.0, b.0), (0, 1));
        assert_eq!(t.len(), 2);
        assert_eq!(
            t.iter().map(|(_, ty)| ty.clone()).collect::<Vec<_>>(),
            vec![IrType::Int, IrType::Bool]
        );
    }

    #[test]
    fn two_declared_types_with_one_layout_are_two_entries() {
        // [3.5]: "Type compatibility is by name". Both [8.4]'s accounting and [7.5]'s
        // reports key on the entry, so they cannot share one.
        let mut t = Types::default();
        let int = t.intern(IrType::Int);
        let price = t.intern(IrType::Named {
            module: "M".to_owned(),
            name: "Price".to_owned(),
            underlying: int,
        });
        let count = t.intern(IrType::Named {
            module: "M".to_owned(),
            name: "Count".to_owned(),
            underlying: int,
        });
        assert_ne!(price, count);
        // And the same declaration, named twice, is one entry.
        let price_again = t.intern(IrType::Named {
            module: "M".to_owned(),
            name: "Price".to_owned(),
            underlying: int,
        });
        assert_eq!(price, price_again);
        // A tag changes what mixes with what [7.4], never a layout.
        assert_eq!(t.underlying(price), int);
        assert_eq!(t.units(price), t.units(int));
    }

    #[test]
    fn the_sizes_of_section_eight_four() {
        let (mut t, int, _byte) = scalars();
        assert_eq!(t.units(int), 1);

        // "a tree node with a key and two children is 4 units" [8.4].
        //
        // Also the recursive case: `Node` holds two `ref Node`, so its id must exist
        // before its fields can be interned. Declare, then define.
        let node = t.declare_record("Tree", "Node");
        let noderef = t.intern(IrType::Ref(node));
        let real = t.intern(IrType::Record {
            module: "Tree".to_owned(),
            name: "Node".to_owned(),
            fields: vec![
                Field {
                    name: "key".to_owned(),
                    ty: int,
                    offset: 1,
                },
                Field {
                    name: "left".to_owned(),
                    ty: noderef,
                    offset: 2,
                },
                Field {
                    name: "right".to_owned(),
                    ty: noderef,
                    offset: 3,
                },
            ],
        });
        assert_eq!(
            real, node,
            "a record is identified by module::name (ir.md §8.1)"
        );
        assert_eq!(t.units(real), 4);
        // And the same fields reached the declared id, by the other route.
        let mut u = Types::default();
        let int2 = u.intern(IrType::Int);
        let n2 = u.declare_record("Tree", "Node");
        let r2 = u.intern(IrType::Ref(n2));
        u.define_record(
            n2,
            vec![
                Field {
                    name: "key".to_owned(),
                    ty: int2,
                    offset: 1,
                },
                Field {
                    name: "left".to_owned(),
                    ty: r2,
                    offset: 2,
                },
                Field {
                    name: "right".to_owned(),
                    ty: r2,
                    offset: 3,
                },
            ],
        );
        assert_eq!(u.units(n2), 4);

        // "a 1000-character string is 1001" — a string is a `ref array of char` [3.4].
        let ch = t.intern(IrType::Char);
        let s = t.intern(IrType::RefArray(ch));
        assert_eq!(t.units(s), 1, "the reference itself is one unit");
        // The *object* is 1 + n, since `n` is not in the type.
        assert_eq!(t.ref_array_object_units(ch, 1000), 1001);

        // And a buffer of bytes is a byte array and not an `int` array [7.3]: 1000 bytes
        // are 125 units, not 1000. The element is still 1 unit on its own and as a
        // field — the rule is about the array, which is why both array forms ask the
        // type table rather than multiplying by the element's size.
        let by = t.intern(IrType::Byte);
        assert_eq!(t.units(by), 1, "a `byte` on its own is one unit");
        assert_eq!(t.ref_array_object_units(by, 1000), 126);
        assert_eq!(t.elements_units(by, 1000), 125);
        assert_eq!(t.elements_units(by, 1), 1, "⌈1 / 8⌉");
        assert_eq!(t.elements_units(by, 8), 1);
        assert_eq!(t.elements_units(by, 9), 2);
        assert_eq!(t.elements_units(by, 0), 0);
        let fixed_bytes = t.intern(IrType::Array {
            length: 1000,
            element: by,
        });
        assert_eq!(t.units(fixed_bytes), 125, "a fixed-length byte array too");
        // A record field of byte-array type is counted by the same rule, plus the header.
        let buf = t.declare_record("Net", "Buffer");
        t.define_record(
            buf,
            vec![Field {
                name: "data".to_owned(),
                ty: fixed_bytes,
                offset: 1,
            }],
        );
        assert_eq!(t.units(buf), 126);

        // `fixed(p, s)` is ⌈p / 18⌉.
        let f = t.intern(IrType::Fixed {
            precision: 19,
            scale: 2,
        });
        assert_eq!(t.units(f), 2);
    }

    #[test]
    fn an_array_of_bytes_is_eight_to_a_unit() {
        // [8.4]: `byte` is "1 on its own or as a field; an array of `n` bytes is
        // ⌈n / 8⌉". This is the one place an element's own size is not what an array of
        // them costs, which is why it is a separate branch rather than a multiplication.
        let (mut t, _int, byte) = scalars();
        assert_eq!(t.units(byte), 1);
        let buf = t.intern(IrType::Array {
            length: 9,
            element: byte,
        });
        assert_eq!(t.units(buf), 2);
        let empty = t.intern(IrType::Array {
            length: 0,
            element: byte,
        });
        assert_eq!(t.units(empty), 0);
        let exact = t.intern(IrType::Array {
            length: 16,
            element: byte,
        });
        assert_eq!(t.units(exact), 2);

        // A named `byte` is still a byte: the rule follows `underlying`.
        let named = t.intern(IrType::Named {
            module: "M".to_owned(),
            name: "Octet".to_owned(),
            underlying: byte,
        });
        let named_buf = t.intern(IrType::Array {
            length: 9,
            element: named,
        });
        assert_eq!(t.units(named_buf), 2);
    }

    #[test]
    fn a_tap_owns_nothing_and_a_ref_owns() {
        // The distinction the slot map exists to record [7.6]: a release walk looks at
        // owners, and a `tap` is not one.
        let (mut t, int, _byte) = scalars();
        let rec = t.intern(IrType::Record {
            module: "M".to_owned(),
            name: "R".to_owned(),
            fields: vec![Field {
                name: "x".to_owned(),
                ty: int,
                offset: 1,
            }],
        });
        let owner = t.intern(IrType::Ref(rec));
        let tap = t.intern(IrType::Tap(rec));
        assert!(t.owns_references(owner));
        assert!(!t.owns_references(tap));

        // Transitively, through a record and through an array.
        let holds_owner = t.intern(IrType::Record {
            module: "M".to_owned(),
            name: "HoldsOwner".to_owned(),
            fields: vec![Field {
                name: "r".to_owned(),
                ty: owner,
                offset: 1,
            }],
        });
        let holds_tap = t.intern(IrType::Record {
            module: "M".to_owned(),
            name: "HoldsTap".to_owned(),
            fields: vec![Field {
                name: "t".to_owned(),
                ty: tap,
                offset: 1,
            }],
        });
        assert!(t.owns_references(holds_owner));
        assert!(!t.owns_references(holds_tap));
        let arr = t.intern(IrType::Array {
            length: 4,
            element: owner,
        });
        assert!(t.owns_references(arr));

        // Neither a `task` nor a `mailbox` is an owning reference: they are handles the
        // runtime accounts for, not objects of this task's heap [8.1], [8.10].
        let task = t.intern(IrType::Task);
        let mbox = t.intern(IrType::Mailbox(rec));
        assert!(!t.owns_references(task));
        assert!(!t.owns_references(mbox));
    }

    #[test]
    fn a_frame_counts_its_slots_into_the_live_size() {
        // [8.5.1]: "entering a procedure adds its frame and leaving subtracts it".
        let (mut t, int, _byte) = scalars();
        let wide = t.intern(IrType::Fixed {
            precision: 37,
            scale: 2,
        });
        let p = Procedure {
            module: "M".to_owned(),
            name: "f".to_owned(),
            slots: vec![
                Slot {
                    ty: int,
                    owns: false,
                    borrows: true,
                    parameter: true,
                },
                Slot {
                    ty: wide,
                    owns: false,
                    borrows: false,
                    parameter: false,
                },
            ],
            params: 1,
            result: None,
            places: 0,
            blocks: vec![],
            regions: vec![],
            defers: 0,
            sites: vec![],
        };
        // 1 for the `int`, 3 for the ⌈37/18⌉ decimal.
        assert_eq!(p.frame_units(&t), 4);
    }

    #[test]
    fn the_textual_form_is_a_function_of_the_program() {
        let (mut t, int, _byte) = scalars();
        let b = t.intern(IrType::Bool);
        let proc = Procedure {
            module: "M".to_owned(),
            name: "f".to_owned(),
            slots: vec![
                Slot {
                    ty: int,
                    owns: false,
                    borrows: true,
                    parameter: true,
                },
                Slot {
                    ty: b,
                    owns: false,
                    borrows: false,
                    parameter: false,
                },
            ],
            params: 1,
            result: Some(int),
            places: 0,
            blocks: vec![Block {
                label: Label(0),
                instrs: vec![
                    Instr::Charge {
                        steps: 1,
                        event: steps::Event::ProcedureEntry,
                    },
                    Instr::Compare {
                        op: CmpOp::Lt,
                        dst: Place::Slot(1),
                        left: Place::Slot(0),
                        right: Place::Slot(0),
                    },
                    Instr::Ret {
                        value: Some(Place::Slot(0)),
                    },
                ],
            }],
            regions: vec![],
            defers: 0,
            sites: vec!["a < a".to_owned()],
        };
        let program = Program {
            types: t,
            constants: Constants::default(),
            modules: vec![Module {
                name: "M".to_owned(),
                shares: vec![],
                procedures: vec![proc],
                exceptions: vec![],
            }],
            main: "M".to_owned(),
            options: crate::options::Options::default(),
        };
        let out = text(&program);
        assert_eq!(
            out,
            text(&program),
            "the same program must write the same text"
        );
        assert!(out.contains("program main=M"), "{out}");
        assert!(out.contains("0 int"), "{out}");
        assert!(out.contains("proc M::f params=1 result=0"), "{out}");
        assert!(out.contains("slot 0 : 0 param"), "{out}");
        assert!(out.contains("site 0 \"a < a\""), "{out}");
        assert!(out.contains("lt s1 s0 s0"), "{out}");
        // No host path, no timestamp, no pointer (ADR-008).
        assert!(!out.contains('/'), "no paths: {out}");
    }

    #[test]
    fn every_rounding_mode_has_the_name_the_reference_uses() {
        // The textual form prints these, and [9.5] names them, so the two must agree.
        for (mode, name) in [
            (RoundMode::HalfAway, "RoundHalfAway"),
            (RoundMode::HalfEven, "RoundHalfEven"),
            (RoundMode::Down, "RoundDown"),
            (RoundMode::Up, "RoundUp"),
            (RoundMode::Floor, "RoundFloor"),
            (RoundMode::Ceiling, "RoundCeiling"),
        ] {
            assert_eq!(mode.name(), name);
        }
    }
}
