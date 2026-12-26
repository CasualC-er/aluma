//! The IR verifier (`ir.md` §8).
//!
//! Two jobs, and the second is the one that justifies the code.
//!
//! The first is to catch a lowering bug as a rejected artifact. With no interpreter to
//! act as an oracle (ADR-013), a malformed IR that happens to run is a wrong answer
//! found much later, in a differential or in a conformance case, with nothing pointing
//! at the instruction that caused it.
//!
//! The second is that this is a **trust boundary**. [`super::binary::read`] turns
//! arbitrary bytes into a [`Program`], and such a program holds none of the invariants
//! the constructors maintain: it can name a type that does not exist, or make a record
//! a field of itself. Nothing may walk an unverified program — [`Types::units`] recurses
//! over the type graph and would not terminate on a cyclic one. The acyclicity check of
//! §8.1 is therefore load-bearing and runs before anything that recurses.

use std::collections::{BTreeMap, BTreeSet};

use super::regions::targets;
use super::{
    Block, Constant, DecOp, Instr, IrType, Place, Procedure, Program, Through, TypeId, Types,
};
use crate::exception::Predefined;
use crate::steps;

/// One reason an IR was rejected.
///
/// A string rather than a structured identity: the verifier's output is read by a person
/// fixing the compiler, never matched on by the compiler itself, and a wrong artifact is
/// a bug in `almc` rather than a condition it recovers from.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Fault {
    /// Where it was found: `"M::f"`, `"M::f, block 2, instruction 7"`, `"type 4"`.
    pub at: String,
    pub what: String,
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.at, self.what)
    }
}

/// Verify a whole program.
///
/// Returns every fault found, not just the first: a lowering bug usually shows up as a
/// family of them, and the shape of the family says more than the earliest member.
/// An empty result means the program may be walked.
pub fn verify(program: &Program) -> Vec<Fault> {
    let mut v = Verifier {
        program,
        faults: Vec::new(),
    };
    v.types();
    // Everything past this point may recurse over the type graph, so it runs only once
    // the graph is known to be finite and in range.
    if !v.faults.is_empty() {
        return v.faults;
    }
    // Ids held *outside* the type table — in slots, results and `share` declarations —
    // are checked next and separately, because `frame` and the place typing dereference
    // them. Found by a test that put a slot's type past the end and got an index panic
    // out of the verifier itself.
    v.type_ids_outside_the_table();
    if !v.faults.is_empty() {
        return v.faults;
    }
    v.constants();
    v.names();
    for module in &program.modules {
        for share in &module.shares {
            v.procedure(&share.init);
        }
        for proc in &module.procedures {
            v.procedure(proc);
        }
    }
    v.faults
}

struct Verifier<'a> {
    program: &'a Program,
    faults: Vec<Fault>,
}

impl<'a> Verifier<'a> {
    fn fault(&mut self, at: impl Into<String>, what: impl Into<String>) {
        self.faults.push(Fault {
            at: at.into(),
            what: what.into(),
        });
    }

    fn types_of(&self) -> &'a Types {
        &self.program.types
    }

    // -- §8.1 Types ------------------------------------------------------

    /// Ids in range, and the **value-edge graph is acyclic**.
    ///
    /// Not a style rule: `units` and the release walk recurse over value edges, so a
    /// crafted artifact with a cycle in them would not terminate. Reference edges are
    /// exempt and must be, since a list node holds a `ref` to a list node; they are also
    /// safe, because a reference costs one unit without the referent being consulted.
    fn types(&mut self) {
        let types = self.types_of();
        let count = types.len() as u32;
        let mut pending = Vec::new();
        for (id, ty) in types.iter() {
            let at = format!("type {}", id.0);
            let mut mentions = |to: TypeId, what: &str| {
                if to.0 >= count {
                    pending.push((
                        at.clone(),
                        format!(
                            "{what} is type {}, past the table's end ({count} entries)",
                            to.0
                        ),
                    ));
                }
            };
            match ty {
                IrType::Int | IrType::Bool | IrType::Char | IrType::Byte | IrType::Fixed { .. } => {
                }
                IrType::Task | IrType::File | IrType::Listener => {}
                IrType::Procedure { params, result, .. } => {
                    for (i, p) in params.iter().enumerate() {
                        if let Some(t) = p {
                            mentions(*t, &format!("parameter {i}"));
                        }
                    }
                    if let Some(t) = result {
                        mentions(*t, "the result");
                    }
                }
                IrType::Record { fields, .. } => {
                    for f in fields {
                        mentions(f.ty, &format!("field `{}`", f.name));
                    }
                }
                IrType::Array { element, .. } => mentions(*element, "the element type"),
                IrType::RefArray(e) | IrType::TapArray(e) => mentions(*e, "the element type"),
                IrType::Ref(t) | IrType::Tap(t) => mentions(*t, "the referent"),
                IrType::Inbox(t)
                | IrType::Mailbox(t)
                | IrType::Reply(t)
                | IrType::View(t)
                | IrType::Publisher(t) => mentions(*t, "the message type"),
                IrType::Named { underlying, .. } => mentions(*underlying, "the underlying type"),
            }
        }
        for (at, what) in pending {
            self.fault(at, what);
        }
        if self.faults.is_empty() {
            self.value_edges_are_acyclic();
            self.referents();
        }
    }

    /// Depth-first over value edges only, with the usual three colours.
    ///
    /// A value cycle is not merely a verifier hazard: a record that contains itself by
    /// value is infinitely large, so there is no layout for it and [8.4] has no size to
    /// charge. Reference edges are skipped — that is the whole point of a reference.
    fn value_edges_are_acyclic(&mut self) {
        #[derive(Clone, Copy, PartialEq)]
        enum Mark {
            Open,
            Done,
        }
        let types = self.types_of();
        let mut mark: BTreeMap<u32, Mark> = BTreeMap::new();
        let mut found: Vec<(String, String)> = Vec::new();
        // An explicit stack: a crafted artifact may be 2^32 types deep, and a recursive
        // walk would overflow this process's stack rather than report the fault.
        for (root, _) in types.iter() {
            if mark.contains_key(&root.0) {
                continue;
            }
            let mut stack: Vec<(TypeId, usize)> = vec![(root, 0)];
            mark.insert(root.0, Mark::Open);
            while let Some((id, child)) = stack.pop() {
                let edges = value_edges(types.get(id));
                match edges.get(child) {
                    None => {
                        mark.insert(id.0, Mark::Done);
                    }
                    Some(&to) => {
                        stack.push((id, child + 1));
                        match mark.get(&to.0) {
                            Some(Mark::Open) => found.push((
                                format!("type {}", to.0),
                                format!(
                                    "is reachable from itself through types that hold it by value \
                                     (type {} is on the path); such a type has no finite size",
                                    id.0
                                ),
                            )),
                            Some(Mark::Done) => {}
                            None => {
                                mark.insert(to.0, Mark::Open);
                                stack.push((to, 0));
                            }
                        }
                    }
                }
            }
        }
        for (at, what) in found {
            self.fault(at, what);
        }
    }

    /// A reference names a record or an array, never another reference (§8.1).
    ///
    /// Separate from [`Self::types`] because it looks *through* ids, which is only safe
    /// once they are known to be in range and acyclic.
    fn referents(&mut self) {
        let types = self.types_of();
        let mut pending = Vec::new();
        for (id, ty) in types.iter() {
            let target = match ty {
                IrType::Ref(t) | IrType::Tap(t) => *t,
                _ => continue,
            };
            let kind = match types.get(types.underlying(target)) {
                IrType::Record { .. } | IrType::Array { .. } => continue,
                // No arm for `RefArray`/`TapArray`. There was one, and it defeated the
                // rule this function exists to check: a `ref` whose target was itself a
                // `ref array of T` verified cleanly. `almc0` could reach it — `type Buf
                // is ref array of int; var p: ref Buf;` interned `Ref(RefArray(int))` —
                // and the checker now refuses that, so nothing legitimate produces one.
                other => format!("{other:?}"),
            };
            pending.push((
                format!("type {}", id.0),
                format!("a reference names {kind}; only a record or an array can be referred to"),
            ));
        }
        for (at, what) in pending {
            self.fault(at, what);
        }
    }

    /// Every `TypeId` the program holds outside the type table itself (§8.1).
    ///
    /// Separate from [`Self::types`] and run before anything that dereferences one: a
    /// slot whose type is past the end would otherwise panic inside `owns_references`,
    /// which turns a rejected artifact into a crashed compiler.
    fn type_ids_outside_the_table(&mut self) {
        let count = self.types_of().len() as u32;
        let mut pending = Vec::new();
        for m in &self.program.modules {
            for (i, sh) in m.shares.iter().enumerate() {
                if sh.ty.0 >= count {
                    pending.push((
                        format!("{}::{}", m.name, sh.name),
                        format!("`share` {i} has type {}, past the table's end", sh.ty.0),
                    ));
                }
            }
            for p in m.procedures.iter().chain(m.shares.iter().map(|s| &s.init)) {
                let who = format!("{}::{}", p.module, p.name);
                for (i, slot) in p.slots.iter().enumerate() {
                    if slot.ty.0 >= count {
                        pending.push((
                            who.clone(),
                            format!("slot {i} has type {}, past the table's end", slot.ty.0),
                        ));
                    }
                }
                if let Some(r) = p.result
                    && r.0 >= count
                {
                    pending.push((
                        who.clone(),
                        format!("the result is type {}, past the table's end", r.0),
                    ));
                }
            }
        }
        for (at, what) in pending {
            self.fault(at, what);
        }
    }

    fn constants(&mut self) {
        let mut pending = Vec::new();
        for (id, k) in self.program.constants.iter() {
            if let Constant::Fixed {
                digits, negative, ..
            } = k
            {
                // The same invariant the leading-zero rule below enforces, for the one
                // value that has a sign to spell twice. After that rule a zero magnitude
                // can only be `"0"`, so `-0` and `0` would be two spellings of one value
                // and therefore two artifacts for one program (§7).
                if *negative && digits.bytes().all(|b| b == b'0') {
                    pending.push((
                        format!("constant {}", id.0),
                        "a `fixed` constant is a negative zero, so the value has two spellings"
                            .to_owned(),
                    ));
                }
                if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    pending.push((
                        format!("constant {}", id.0),
                        format!("a `fixed` constant's digits are {digits:?}, not a run of decimal digits"),
                    ));
                } else if digits.len() > 1 && digits.starts_with('0') {
                    // Canonical form: one representation per value, or two programs that
                    // differ only in a leading zero would have different bytes (§7).
                    pending.push((
                        format!("constant {}", id.0),
                        format!("a `fixed` constant's digits {digits:?} have a leading zero, so the value has two spellings"),
                    ));
                }
            }
        }
        for (at, what) in pending {
            self.fault(at, what);
        }
    }

    // -- §8.6 Names ------------------------------------------------------

    fn names(&mut self) {
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut pending = Vec::new();
        for m in &self.program.modules {
            if !seen.insert(&m.name) {
                pending.push((m.name.clone(), "two modules share this name".to_owned()));
            }
            let mut procs: BTreeSet<&str> = BTreeSet::new();
            for p in m.procedures.iter().chain(m.shares.iter().map(|s| &s.init)) {
                if p.module != m.name {
                    pending.push((
                        format!("{}::{}", p.module, p.name),
                        format!(
                            "is held by module {} but says it belongs to {}",
                            m.name, p.module
                        ),
                    ));
                }
                if !procs.insert(&p.name) {
                    pending.push((
                        format!("{}::{}", m.name, p.name),
                        "two procedures share this name".to_owned(),
                    ));
                }
            }
        }
        if !self
            .program
            .modules
            .iter()
            .any(|m| m.name == self.program.main)
        {
            pending.push((
                self.program.main.clone(),
                "is named as the main module but is not in the program".to_owned(),
            ));
        }
        for (at, what) in pending {
            self.fault(at, what);
        }
    }

    /// Does the program define this procedure, or does the runtime supply it?
    ///
    /// A `std` procedure implemented in `almrt` is an ordinary Alúma procedure that
    /// happens to be written in the host language (`abi.md` §12), so a call to one is a
    /// call to something that will exist at link time. Its *arity* is still checked,
    /// which is the part a mismatch would turn into a wrong-sized call frame.
    /// The result type of a procedure the program defines, if it has one.
    ///
    /// `None` for a procedure with no result *and* for one this program does not define:
    /// the runtime's own procedures (abi §12) are declared nowhere in the artifact, so
    /// nothing here knows their shapes, and `defined_here` is what tells the two apart.
    /// How many parameters a callee declares, and whether it has a result -- for either
    /// kind of callee, since a `call` names both the same way (abi §5).
    ///
    /// Two separate half-answers were here before: an arity check that only looked at
    /// runtime-supplied names, and a result check that only looked at ones the program
    /// defines. Between them a user procedure could be called with the wrong number of
    /// arguments and a `std` one with a result could be called with nowhere to put it --
    /// the first desynchronises the callee's frame from the caller's arguments, and the
    /// second is the store through a null `%out` the arm below exists to prevent.
    fn signature_of(&self, module: &str, name: &str) -> Option<(usize, bool)> {
        if module == crate::library::MODULE
            && let Some(l) = crate::library::supplied(name)
        {
            return Some((l.params as usize, l.result));
        }
        let proc = self
            .program
            .modules
            .iter()
            .find(|m| m.name == module)?
            .procedures
            .iter()
            .find(|p| p.name == name)?;
        Some((proc.params as usize, proc.result.is_some()))
    }

    fn has_procedure(&self, module: &str, name: &str) -> bool {
        // Either kind of runtime symbol: a library procedure the runtime supplies, or
        // one of the helpers the compiler alone emits (`library::EMITTED`). Both are
        // ordinary procedures by the time they are called (abi §5), and neither has a
        // body in the program.
        if module == crate::library::MODULE && crate::library::supplied(name).is_some() {
            return true;
        }
        self.program.modules.iter().any(|m| {
            m.name == module
                && (m.procedures.iter().any(|p| p.name == name)
                    || m.shares.iter().any(|s| s.init.name == name))
        })
    }

    fn has_exception(&self, module: &str, name: &str) -> bool {
        if module.is_empty() {
            return Predefined::from_name(name).is_some();
        }
        self.program
            .modules
            .iter()
            .any(|m| m.name == module && m.exceptions.iter().any(|e| e == name))
    }

    // -- Procedures ------------------------------------------------------

    fn procedure(&mut self, p: &Procedure) {
        let who = format!("{}::{}", p.module, p.name);
        self.frame(p, &who);
        self.blocks(p, &who);
        self.snippets(p, &who);
        self.regions_table(p, &who);
        self.region_stacks(p, &who);
        self.body(p, &who);
    }

    /// §8.3 Slot-map coverage.
    fn frame(&mut self, p: &Procedure, who: &str) {
        if p.params as usize > p.slots.len() {
            self.fault(
                who,
                format!(
                    "declares {} parameters but only {} slots",
                    p.params,
                    p.slots.len()
                ),
            );
            return;
        }
        let types = self.types_of();
        let mut pending = Vec::new();
        for (i, slot) in p.slots.iter().enumerate() {
            let is_param = (i as u32) < p.params;
            if slot.parameter != is_param {
                pending.push(format!(
                    "slot {i} is {}marked as a parameter, but the first {} slots are the parameters",
                    if slot.parameter { "" } else { "not " },
                    p.params
                ));
            }
            if slot.parameter && slot.owns {
                // [7.2]: a parameter borrows, so it never owns. Were it marked as an
                // owner, the release walk of §4 would free the caller's object.
                pending.push(format!(
                    "slot {i} is a parameter and is marked as owning; a parameter \
                     borrows and is released by the caller [7.2]"
                ));
            }
            if slot.borrows && !types.owns_storage(slot.ty) {
                pending.push(format!(
                    "slot {i} is marked as borrowing but its type owns no storage; \
                     the flag says `owns_storage` and not `owns`"
                ));
            }
            if slot.borrows && slot.owns {
                // The whole point of [7.2]: a borrow does not own. Were it marked as an
                // owner, the release walk of §4 would free the caller's object.
                pending.push(format!(
                    "slot {i} both borrows and owns; a borrow reaches the caller's \
                     object without owning it [7.2, 7.6]"
                ));
            }
            // `owns_storage` and not `owns_references`: a decimal's limbs are an object
            // (abi §11.1), so the word holding one owns storage exactly as a `ref` does,
            // and the slot map's job is to say "a release walk must look here". While the
            // two were separate questions, a `fixed` slot was released by a special case
            // in the backend and a `fixed` *field* was released by nobody.
            let owns = !slot.borrows && types.owns_storage(slot.ty);
            if slot.owns != owns {
                pending.push(format!(
                    "slot {i}'s slot map says owns={} but its type and its borrowing \
                     flag say {owns} (ir.md §8.3: the release walk reads this map)",
                    slot.owns
                ));
            }
        }
        for what in pending {
            self.fault(who, what);
        }
    }

    /// §8.5, the structural half: distinct labels, existing targets, one terminator.
    fn blocks(&mut self, p: &Procedure, who: &str) {
        let mut pending = Vec::new();
        if p.blocks.is_empty() {
            pending.push("has no blocks; the entry block is the first one".to_owned());
        }
        let mut labels: BTreeSet<u32> = BTreeSet::new();
        for b in &p.blocks {
            if !labels.insert(b.label.0) {
                pending.push(format!("two blocks share the label {}", b.label.0));
            }
        }
        for (bi, b) in p.blocks.iter().enumerate() {
            match b.instrs.iter().position(is_terminator) {
                None => pending.push(format!("block {bi} does not end with a terminator")),
                Some(at) if at + 1 != b.instrs.len() => pending.push(format!(
                    "block {bi} has a terminator at instruction {at}, with {} after it",
                    b.instrs.len() - at - 1
                )),
                Some(_) => {}
            }
            for (ii, instr) in b.instrs.iter().enumerate() {
                for to in targets(instr) {
                    if !labels.contains(&to.0) {
                        pending.push(format!(
                            "block {bi}, instruction {ii} branches to label {}, which no block has",
                            to.0
                        ));
                    }
                }
            }
        }
        for r in &p.regions {
            for (hi, h) in r.handlers.iter().enumerate() {
                if !labels.contains(&h.to.0) {
                    pending.push(format!(
                        "handler {hi} goes to label {}, which no block has",
                        h.to.0
                    ));
                }
            }
        }
        for what in pending {
            self.fault(who, what);
        }
    }

    /// §8.6, the snippet half. The report format is line-oriented, so a newline in a
    /// snippet corrupts the `called from:` chain rather than merely looking wrong.
    fn snippets(&mut self, p: &Procedure, who: &str) {
        let mut pending = Vec::new();
        for (i, s) in p.sites.iter().enumerate() {
            if s.contains('\n') || s.contains('\r') {
                pending.push(format!("snippet {i} contains a line break"));
            }
            if s.contains("  ") {
                pending.push(format!(
                    "snippet {i} contains two spaces in a row; ir.md §6.2 collapses every run of whitespace to one"
                ));
            }
            if s.trim() != s.as_str() {
                pending.push(format!("snippet {i} is not trimmed"));
            }
        }
        for what in pending {
            self.fault(who, what);
        }
    }

    /// §8.5: the nameless handler is last, and appears at most once.
    fn regions_table(&mut self, p: &Procedure, who: &str) {
        let mut pending = Vec::new();
        for (ri, r) in p.regions.iter().enumerate() {
            if r.handlers.is_empty() {
                pending.push(format!("region {ri} has no handlers"));
            }
            for (hi, h) in r.handlers.iter().enumerate() {
                if h.exceptions.is_empty() && hi + 1 != r.handlers.len() {
                    pending.push(format!(
                        "region {ri}'s nameless handler is handler {hi} of {}; [5.2] requires it last",
                        r.handlers.len()
                    ));
                }
            }
        }
        for what in pending {
            self.fault(who, what);
        }
    }

    /// §8.5: the open-region stack is the same on every path to a block.
    ///
    /// Computed by [`super::regions`], which the *backend* also reads to decide where a
    /// failure goes (`abi.md` §6.2). The check and the thing that depends on it are one
    /// computation on purpose: two would come apart as a failure dispatching to the
    /// wrong handler, which no test of either half alone would catch.
    fn region_stacks(&mut self, p: &Procedure, who: &str) {
        for what in super::regions::of(p).faults {
            self.fault(who, what);
        }
    }

    // -- §8.2 and §8.4: the body ------------------------------------------

    fn body(&mut self, p: &Procedure, who: &str) {
        for (bi, b) in p.blocks.iter().enumerate() {
            self.block_body(p, b, bi, who);
        }
    }

    fn block_body(&mut self, p: &Procedure, b: &Block, bi: usize, who: &str) {
        // Place registers are the temporaries of one expression and do not live across a
        // block boundary (§8.2), so the table starts empty in every block.
        let mut defined: BTreeMap<u32, Defined> = BTreeMap::new();
        let mut pending: Vec<(usize, String)> = Vec::new();
        for (ii, instr) in b.instrs.iter().enumerate() {
            let mut bad = |what: String| pending.push((ii, what));

            // Reads.
            for (place, role) in reads(instr) {
                check_place(p, place, role, &defined, &mut bad);
            }
            // Writes, which additionally may not target a `share` [4.2].
            for (place, role) in writes(instr) {
                check_place(p, place, role, &defined, &mut bad);
                if let Place::Computed(i) = place
                    && defined.get(&i).map(|d| d.shared) == Some(true)
                {
                    bad(format!(
                        "writes to place {i}, which names a `share` value and is read-only [4.2]"
                    ));
                }
            }
            // Sites.
            if let Some(site) = site_of(instr)
                && site.0 as usize >= p.sites.len()
            {
                bad(format!(
                    "names site {} but the site table has {} entries (ir.md §8.4)",
                    site.0,
                    p.sites.len()
                ));
            }

            match instr {
                Instr::Field {
                    dst,
                    base,
                    index,
                    through,
                    ..
                } => {
                    let ty = self.base_type(p, *base, &defined);
                    self.through_matches(p, *base, *through, &mut bad, &defined);
                    if let Some(t) = ty.map(|t| self.types_of().underlying(t)) {
                        match self.types_of().get(t) {
                            IrType::Record { fields, .. } if (*index as usize) < fields.len() => {}
                            IrType::Record {
                                fields,
                                module,
                                name,
                            } => bad(format!(
                                "names field {index} of {module}::{name}, which has {} fields",
                                fields.len()
                            )),
                            other => bad(format!("takes a field of {other:?}")),
                        }
                    }
                    defined.insert(
                        *dst,
                        Defined {
                            shared: false,
                            ty: self.field_type(p, *base, *index, &defined),
                        },
                    );
                }
                Instr::Elem {
                    dst, base, through, ..
                } => {
                    let ty = self.base_type(p, *base, &defined);
                    self.through_matches(p, *base, *through, &mut bad, &defined);
                    let element =
                        ty.map(|t| self.types_of().underlying(t)).and_then(|t| {
                            match self.types_of().get(t) {
                                IrType::Array { element, .. } => Some(*element),
                                IrType::RefArray(e) | IrType::TapArray(e) => Some(*e),
                                other => {
                                    bad(format!("indexes {other:?}, which is not an array"));
                                    None
                                }
                            }
                        });
                    defined.insert(
                        *dst,
                        Defined {
                            shared: false,
                            ty: element,
                        },
                    );
                }
                Instr::Copy { dst, src } => {
                    // [7.3]: assigning to a `byte` "raises `Overflow` outside 0 to 255",
                    // and there is "no wrapping". A copy that narrows into a `byte` place
                    // from anything wider must therefore be guarded, immediately before,
                    // by the `bytecheck` on the value it narrows. Without this rule the
                    // omission is invisible: the IR verifies, `almbe` emits a truncating
                    // store, and `b := 300` silently becomes 44.
                    let into = self.own_type(p, *dst, &defined);
                    let from = self.own_type(p, *src, &defined);
                    let types = self.types_of();
                    if into.is_some_and(|t| types.is_byte(t))
                        && from.is_some_and(|t| !types.is_byte(t))
                    {
                        let guarded = ii.checked_sub(1).and_then(|j| b.instrs.get(j)).is_some_and(
                            |i| matches!(i, Instr::ByteCheck { place, .. } if place == src),
                        );
                        if !guarded {
                            bad("narrows into a `byte` place without a `bytecheck` on its \
                                 source immediately before it; [7.3] raises `Overflow` \
                                 outside 0 to 255 and never wraps"
                                .to_owned());
                        }
                    }
                }
                Instr::Shared { dst, module, index } => {
                    let ty = self
                        .program
                        .modules
                        .iter()
                        .find(|m| m.name == *module)
                        .and_then(|m| m.shares.get(*index as usize))
                        .map(|s| s.ty);
                    if ty.is_none() {
                        bad(format!(
                            "names {module}'s `share` {index}, which does not exist"
                        ));
                    }
                    defined.insert(*dst, Defined { shared: true, ty });
                }
                Instr::Load { constant, .. } | Instr::NewText { constant, .. } => {
                    if constant.0 as usize >= self.program.constants.len() {
                        bad(format!(
                            "names constant {}, past the pool's end",
                            constant.0
                        ));
                    } else if matches!(instr, Instr::NewText { .. })
                        && !matches!(self.program.constants.get(*constant), Constant::Text(_))
                    {
                        bad("builds a `String` from a constant that is not text".to_owned());
                    }
                }
                Instr::New { ty, .. } => {
                    if !self.in_range(*ty) {
                        bad(format!("allocates type {}, past the table's end", ty.0));
                    } else if !matches!(
                        self.types_of().get(self.types_of().underlying(*ty)),
                        IrType::Record { .. }
                    ) {
                        bad("`new` names something that is not a record".to_owned());
                    }
                }
                Instr::NewArray { element, .. } => {
                    if !self.in_range(*element) {
                        bad(format!(
                            "allocates an array of type {}, past the table's end",
                            element.0
                        ));
                    }
                }
                Instr::Call {
                    dst,
                    module,
                    name,
                    args,
                    ..
                } => {
                    if let Some((params, _)) = self.signature_of(module, name)
                        && args.len() != params
                    {
                        bad(format!(
                            "calls {module}::{name} with {} arguments; it declares {params}",
                            args.len()
                        ));
                    }
                    if !self.has_procedure(module, name) {
                        bad(format!(
                            "calls {module}::{name}, which the program does not define"
                        ));
                    }
                    // abi §5 gives the callee a pointer to the result place, and a callee
                    // with a result stores through it on every path out. A call that names
                    // no destination hands it a null pointer, so the two must agree: a
                    // discarded result is a temporary, not an absent place (`void f(x)` on
                    // a procedure that has one). Nothing checked this, and the way it
                    // fails is a store to address zero inside the callee.
                    match self.signature_of(module, name) {
                        Some((_, true)) if dst.is_none() => {
                            bad(format!(
                                "calls {module}::{name}, which has a result, without a \
                                 place to put it (abi §5)"
                            ));
                        }
                        Some((_, false)) if dst.is_some() => {
                            bad(format!(
                                "puts a result somewhere, but {module}::{name} has none"
                            ));
                        }
                        _ => {}
                    }
                }
                // A decimal result is a *fresh object*, and the old value of `dst` is
                // released to make room for it (abi §11.1). The release happens while the
                // operands are already in hand, so a `dst` that named an operand would
                // free the storage the operation is about to read. Lowering has always
                // used a fresh temporary; nothing said so, which made it a contract the
                // backend relied on and no one checked.
                Instr::Dec {
                    dst, left, right, ..
                }
                | Instr::DecDiv {
                    dst, left, right, ..
                } => {
                    if dst == left || dst == right {
                        bad("a decimal operation puts its result in one of its own \
                             operands; the operand is released before the operation reads \
                             it (abi §11.1)"
                            .to_owned());
                    }
                }
                Instr::DecNeg { dst, src } | Instr::Rescale { dst, src, .. } => {
                    if dst == src {
                        bad(
                            "a decimal operation puts its result in its own operand; the \
                             operand is released before the operation reads it (abi §11.1)"
                                .to_owned(),
                        );
                    }
                }
                Instr::ProcOf { module, name, .. } => {
                    // The only producer of a code address [7.2], so this is the only
                    // place the name can be checked: a `callp` names a place, and by then
                    // nothing says which procedure put its address there.
                    if !self.has_procedure(module, name) {
                        bad(format!(
                            "takes the address of {module}::{name}, which the program does \
                             not define"
                        ));
                    }
                }
                Instr::CallP {
                    dst, args, callee, ..
                } => {
                    let callee_shape = self.base_type(p, *callee, &defined).map(|id| {
                        let types = &self.program.types;
                        types.get(types.underlying(id)).clone()
                    });
                    // The shape is in the callee place's type, which is what the
                    // `Procedure` type exists for: without it a call through a parameter
                    // could pass any number of arguments to any procedure, and the first
                    // sign of it would be a wrong answer or a crash.
                    if let Some(ty) = callee_shape {
                        if let IrType::Procedure {
                            params, has_result, ..
                        } = &ty
                        {
                            let has_result = *has_result;
                            if params.len() != args.len() {
                                bad(format!(
                                    "calls through a procedure parameter of {} arguments \
                                     with {}",
                                    params.len(),
                                    args.len()
                                ));
                            }
                            if has_result != dst.is_some() {
                                bad(if has_result {
                                    "calls through a procedure parameter that has a \
                                     result, without a place to put it (abi §5)"
                                        .to_owned()
                                } else {
                                    "puts a result somewhere, but the procedure parameter \
                                     called has none"
                                        .to_owned()
                                });
                            }
                        } else {
                            bad("calls through a place that is not a procedure parameter"
                                .to_owned());
                        }
                    }
                }
                Instr::Raise { module, name, .. } => {
                    if !self.has_exception(module, name) {
                        bad(format!(
                            "raises {}{name}, which is neither predefined nor declared there (ir.md §8.6)",
                            if module.is_empty() {
                                String::new()
                            } else {
                                format!("{module}::")
                            }
                        ));
                    }
                }
                Instr::TryEnter { region } | Instr::TryLeave { region } => {
                    if *region as usize >= p.regions.len() {
                        bad(format!(
                            "names region {region}, but there are {}",
                            p.regions.len()
                        ));
                    }
                }
                Instr::DeferRec {
                    record,
                    module,
                    name,
                    ..
                } => {
                    if *record >= p.defers {
                        bad(format!(
                            "names defer record {record}, but the frame has {}",
                            p.defers
                        ));
                    }
                    if !self.has_procedure(module, name) {
                        bad(format!(
                            "defers {module}::{name}, which the program does not define"
                        ));
                    }
                }
                Instr::Charge { steps, event } => match event.pricing() {
                    steps::Pricing::Flat(want) if want == *steps => {}
                    steps::Pricing::Flat(want) => bad(format!(
                        "charges {steps} steps for \"{}\", which [8.4] prices at {want}",
                        event.describe()
                    )),
                    // A limb count or a release walk cannot be charged as a constant: the
                    // constant would be a guess, and the two compilers would have to guess
                    // alike.
                    steps::Pricing::Runtime => bad(format!(
                        "charges a constant {steps} for \"{}\", which [8.4] prices at run \
                         time: it needs a `chargedyn`",
                        event.describe()
                    )),
                    // A copy price may be folded where the graph is fixed by the text,
                    // but never to nothing: the table charges one step per object, and
                    // every site creates at least one.
                    steps::Pricing::EitherWay if *steps >= 1 => {}
                    steps::Pricing::EitherWay => bad(format!(
                        "charges nothing for \"{}\"; a copy price is at least one step per \
                         object [8.4]",
                        event.describe()
                    )),
                },
                Instr::ChargeDyn { event, .. } => {
                    if let steps::Pricing::Flat(want) = event.pricing() {
                        bad(format!(
                            "prices \"{}\" at run time, but [8.4] gives it the constant {want}",
                            event.describe()
                        ));
                    }
                }
                _ => {}
            }

            // §8.4, both directions. A charged event is immediately preceded by its
            // charge, *and* a placed charge is immediately followed by the event it
            // prices. The converse matters as much as the rule: a spurious charge moves
            // the yield point exactly as a missing one does.
            let before = ii.checked_sub(1).and_then(|j| b.instrs.get(j));
            let after = b.instrs.get(ii + 1);
            if let Some(wanted) = charged_event(instr) {
                let paid = match before {
                    Some(Instr::Charge { event, .. }) | Some(Instr::ChargeDyn { event, .. }) => {
                        *event == wanted
                    }
                    _ => false,
                };
                if !paid {
                    pending.push((
                        ii,
                        format!(
                            "is \"{}\", which [8.4] charges: it needs that charge immediately \
                             before it, so that a task out of budget parks before the work \
                             (ir.md §8.4)",
                            wanted.describe()
                        ),
                    ));
                }
            }
            // A dynamic charge names the operands it is priced over, and they must be
            // the ones the instruction it pays for actually uses. Nothing checked this:
            // `chargedyn release s9` in front of `release s3` verified, and a `fixed`
            // charge could name either operand or neither. The cost is a function of
            // those places, so a charge that names the wrong ones has the right row and
            // the wrong number of steps.
            if let Instr::ChargeDyn {
                event,
                operand,
                right,
            } = instr
                && let Some(next) = after
                && charged_event(next) == Some(*event)
                && let Some(want) = priced_operands(next)
                && (*operand, *right) != want
            {
                pending.push((
                    ii,
                    format!(
                        "charges \"{}\" over operands the instruction it pays for does not \
                         use, so the cost is computed from the wrong places (ir.md §3.8)",
                        event.describe()
                    ),
                ));
            }
            if let Instr::Charge { event, .. } | Instr::ChargeDyn { event, .. } = instr {
                match placement(*event) {
                    Placement::ByInstruction if after.and_then(charged_event) != Some(*event) => {
                        pending.push((
                            ii,
                            format!(
                                "charges \"{}\" but the instruction after it is not that \
                                 event; a charge nobody pays for moves the yield point \
                                 (ir.md §8.4)",
                                event.describe()
                            ),
                        ));
                    }
                    Placement::Reserved => {
                        pending.push((
                            ii,
                            format!(
                                "charges \"{}\", whose instruction is reserved for a later \
                                 phase (ir.md §3.9), so nothing can realize it",
                                event.describe()
                            ),
                        ));
                    }
                    _ => {}
                }
            }
        }
        for (ii, what) in pending {
            self.fault(format!("{who}, block {bi}, instruction {ii}"), what);
        }
    }

    fn in_range(&self, ty: TypeId) -> bool {
        (ty.0 as usize) < self.types_of().len()
    }

    /// The declared type of a place, before any dereference.
    fn own_type(
        &self,
        p: &Procedure,
        place: Place,
        defined: &BTreeMap<u32, Defined>,
    ) -> Option<TypeId> {
        match place {
            Place::Slot(i) => p.slots.get(i as usize).map(|s| s.ty),
            Place::Computed(i) => defined.get(&i).and_then(|d| d.ty),
        }
    }

    /// The type a selector on this place reaches into, if it is known.
    fn base_type(
        &self,
        p: &Procedure,
        base: Place,
        defined: &BTreeMap<u32, Defined>,
    ) -> Option<TypeId> {
        let ty = self.own_type(p, base, defined)?;
        match self.types_of().get(self.types_of().underlying(ty)) {
            IrType::Ref(t) | IrType::Tap(t) => Some(*t),
            // A record or array held directly in a slot is selected without a reference.
            _ => Some(ty),
        }
    }

    fn field_type(
        &self,
        p: &Procedure,
        base: Place,
        index: u32,
        defined: &BTreeMap<u32, Defined>,
    ) -> Option<TypeId> {
        let base = self.base_type(p, base, defined)?;
        match self.types_of().get(self.types_of().underlying(base)) {
            IrType::Record { fields, .. } => fields.get(index as usize).map(|f| f.ty),
            _ => None,
        }
    }

    /// A selector through a `tap` is charged a step and compares a generation; through a
    /// `ref` it is free [8.4]. Confusing the two moves where a task yields, so it changes
    /// the program's answers and not only its speed — which is why this is checked here
    /// and not left to `almbe`.
    fn through_matches(
        &self,
        p: &Procedure,
        base: Place,
        through: Through,
        bad: &mut impl FnMut(String),
        defined: &BTreeMap<u32, Defined>,
    ) {
        let Some(ty) = self.own_type(p, base, defined) else {
            return;
        };
        let wanted = match self.types_of().get(self.types_of().underlying(ty)) {
            // Both forms of each, which is the whole point: `tap array of T` was missing
            // and fell through to `Through::Ref`, so every selection through a tap array
            // was rejected -- `s[i]` on a `tap array of char` is the commonest shape
            // there is, and `lib/std`'s `join` is where it first appeared.
            IrType::Ref(_) | IrType::RefArray(_) => Through::Ref,
            IrType::Tap(_) | IrType::TapArray(_) => Through::Tap,
            // Selecting into a record or array held directly needs no dereference, and
            // `ref` is the free form, so that is what the lowering must use.
            _ => Through::Ref,
        };
        if through != wanted {
            bad(format!(
                "selects through a `{}` but the base is a `{}`; the two are charged                  differently [8.4], so this moves where the task yields",
                match through {
                    Through::Ref => "ref",
                    Through::Tap => "tap",
                },
                match wanted {
                    Through::Ref => "ref",
                    Through::Tap => "tap",
                }
            ));
        }
    }
}

struct Defined {
    /// Whether this place names a `share` value, which is read-only [4.2].
    shared: bool,
    ty: Option<TypeId>,
}

fn check_place(
    p: &Procedure,
    place: Place,
    role: &str,
    defined: &BTreeMap<u32, Defined>,
    bad: &mut impl FnMut(String),
) {
    match place {
        Place::Slot(i) => {
            if i as usize >= p.slots.len() {
                bad(format!(
                    "{role} is slot {i}, but the frame has {} slots",
                    p.slots.len()
                ));
            }
        }
        Place::Computed(i) => {
            if i >= p.places {
                bad(format!(
                    "{role} is place {i}, but the procedure declares {}",
                    p.places
                ));
            } else if !defined.contains_key(&i) {
                bad(format!(
                    "{role} is place {i}, which this block does not define before here \
                     (ir.md §8.2: a place register does not live across a block boundary)"
                ));
            }
        }
    }
}

/// The ids a type holds **by value**: the edges `units` and the release walk follow.
///
/// A `ref`, `tap`, `inbox`, `mailbox`, `reply`, `view` or `publisher` is one unit and
/// does not reach its argument's layout, so those edges are not here.
fn value_edges(ty: &IrType) -> Vec<TypeId> {
    match ty {
        IrType::Record { fields, .. } => fields.iter().map(|f| f.ty).collect(),
        IrType::Array { element, .. } => vec![*element],
        IrType::Named { underlying, .. } => vec![*underlying],
        _ => Vec::new(),
    }
}

fn is_terminator(i: &Instr) -> bool {
    matches!(
        i,
        Instr::Br { .. }
            | Instr::BrIf { .. }
            | Instr::Ret { .. }
            | Instr::Raise { .. }
            | Instr::Reraise
    )
}

fn site_of(i: &Instr) -> Option<super::Site> {
    match i {
        Instr::Field { site, .. }
        | Instr::Elem { site, .. }
        | Instr::NewText { site, .. }
        | Instr::Borrow { site, .. }
        | Instr::Release { site, .. }
        | Instr::Int { site, .. }
        | Instr::IntNeg { site, .. }
        | Instr::Dec { site, .. }
        | Instr::DecDiv { site, .. }
        | Instr::Rescale { site, .. }
        | Instr::ToInt { site, .. }
        | Instr::ByteCheck { site, .. }
        | Instr::New { site, .. }
        | Instr::NewArray { site, .. }
        | Instr::Call { site, .. }
        | Instr::CallP { site, .. }
        | Instr::Raise { site, .. }
        | Instr::DeferRec { site, .. } => Some(*site),
        _ => None,
    }
}

/// The row of [8.4] an instruction is charged under, when the charge sits immediately
/// before it.
///
/// **Exhaustive on purpose.** Every instruction either names a row or is explicitly
/// free, so a new instruction cannot be added without someone deciding which it is —
/// which is the failure mode the step table has no other defence against. An
/// unclassified instruction that should have been charged is invisible: the IR verifies,
/// the program runs, and a task yields one step late, which moves the round its next
/// `send` lands in [8.7].
///
/// The three rows this cannot see are the ones placed by the *shape* of the program
/// rather than by an instruction — a simple statement, a condition, and entering a
/// procedure. Those are audited against the source instead, by
/// `almc0/tests/charges.rs`, because only the AST knows how many statements there were.
fn charged_event(i: &Instr) -> Option<steps::Event> {
    match i {
        // Priced by the type of an operand.
        Instr::Field {
            through: Through::Tap,
            ..
        }
        | Instr::Elem {
            through: Through::Tap,
            ..
        } => Some(steps::Event::TapReach),
        Instr::Borrow { .. } => Some(steps::Event::TapConvert),
        // Taking a procedure's address is free: [8.4] charges entering a procedure, and
        // the `callp` that consumes this is where that is charged, exactly as for a
        // `call`. Naming one costs nothing because nothing happens.
        Instr::ProcOf { .. } => None,
        // `send` is priced by [8.4] at "the copy price of the objects copied" and
        // `receive` by the release it may have to do first, and neither count exists until
        // the runtime has walked the graph. Both are charged there, as a release is
        // (ADR-006), so there is no charge in front of either for the verifier to place.
        Instr::Send { .. } | Instr::Receive { .. } | Instr::Publish { .. } => None,
        // [8.4] prices a `spawn` at "1 plus the copy price of the copied arguments". The
        // charge in front of the instruction is the 1; the copy price is the runtime's,
        // for the reason `send`'s is.
        Instr::Spawn { .. } => Some(steps::Event::Spawn),
        // The one-step task operations [8.4]. All of them are library procedures with the
        // ordinary convention (abi §12), so the *name* is what identifies them, as it was
        // for `spawn` before `spawn` grew arguments. Recognised from one list, so a new one
        // cannot be added to the library and left uncharged.
        Instr::Call { module, name, .. }
            if module == crate::library::MODULE
                && crate::steps::TASK_OPERATIONS.contains(&name.as_str()) =>
        {
            Some(steps::Event::TaskOperation)
        }

        // Priced at run time.
        Instr::Dec { op, .. } => Some(match op {
            DecOp::Add | DecOp::Sub => steps::Event::FixedAddSub,
            DecOp::Mul => steps::Event::FixedMulDiv,
        }),
        Instr::DecDiv { .. } => Some(steps::Event::FixedMulDiv),
        Instr::New { .. } | Instr::NewArray { .. } | Instr::NewText { .. } => {
            Some(steps::Event::CopyPrice)
        }
        Instr::Release { .. } => Some(steps::Event::Release),

        // Free: "`int` and `byte` arithmetic, comparison, indexing | free" [8.4], and
        // expressions in general, "because their size is fixed by the program text".
        Instr::Field {
            through: Through::Ref,
            ..
        }
        | Instr::Elem {
            through: Through::Ref,
            ..
        }
        | Instr::Shared { .. }
        | Instr::Load { .. }
        | Instr::Copy { .. }
        | Instr::Move { .. }
        | Instr::Taken { .. }
        | Instr::Nil { .. }
        | Instr::Int { .. }
        | Instr::IntNeg { .. }
        | Instr::DecNeg { .. }
        | Instr::Rescale { .. }
        | Instr::Compare { .. }
        | Instr::Same { .. }
        | Instr::Not { .. }
        | Instr::ToInt { .. }
        | Instr::ByteCheck { .. } => None,

        // Charged elsewhere, not here. A `call` is charged *inside* the callee, by its
        // procedure-entry charge, which is why a call is not a charged event at the call
        // site; the statement charge covers the statement it is part of. `ret`, `raise`
        // and `reraise` are charged by the unwinder, one step per frame (ADR-006), which
        // no emitted instruction can count.
        Instr::Call { .. }
        | Instr::CallP { .. }
        | Instr::Br { .. }
        | Instr::BrIf { .. }
        | Instr::Ret { .. }
        | Instr::TryEnter { .. }
        | Instr::TryLeave { .. }
        | Instr::Raise { .. }
        | Instr::Reraise
        | Instr::Status { .. }
        | Instr::DeferRec { .. }
        | Instr::Charge { .. }
        | Instr::ChargeDyn { .. } => None,
    }
}

/// Is this row charged immediately before the instruction that realizes it?
/// The places a dynamically priced instruction is priced over, in the order a
/// `chargedyn` must name them. `None` for an instruction that is not priced that way.
fn priced_operands(i: &Instr) -> Option<(Place, Option<Place>)> {
    match i {
        // [8.4] prices both `fixed` rows over both operands.
        Instr::Dec { left, right, .. } | Instr::DecDiv { left, right, .. } => {
            Some((*left, Some(*right)))
        }
        Instr::Release { place, .. } => Some((*place, None)),
        // A copy price is priced over the length, and only when it is not folded; a
        // folded one is an `Instr::Charge` and never reaches here.
        Instr::NewArray { length, .. } => Some((*length, None)),
        _ => None,
    }
}

/// How a step-table row is placed, and therefore what the verifier can check about it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Placement {
    /// An instruction realizes it, and `charged_event` recognises that instruction, so
    /// the charge must sit immediately before it and nothing else may sit there.
    ByInstruction,
    /// Placed by the shape of the program — a statement, a condition, entering a
    /// procedure — or, for the frame unwind, not emitted at all (ADR-006). The verifier
    /// does not know how many statements there were; `almc0/tests/charges.rs` audits
    /// these against the parse tree instead.
    ByProgramShape,
    /// The instruction that would realize it is reserved for a later phase (`ir.md`
    /// §3.9), so no artifact can contain this charge yet and one that does is malformed.
    Reserved,
}

/// How this row is placed.
const fn placement(e: steps::Event) -> Placement {
    match e {
        steps::Event::TapReach
        | steps::Event::TapConvert
        | steps::Event::FixedAddSub
        | steps::Event::FixedMulDiv
        | steps::Event::CopyPrice
        | steps::Event::Release => Placement::ByInstruction,
        steps::Event::Statement
        | steps::Event::Condition
        | steps::Event::ProcedureEntry
        | steps::Event::FrameUnwind => Placement::ByProgramShape,
        // `spawn` is realized by the call to the library procedure of that name, not by
        // an opcode of its own: [9] makes it a library procedure and abi §12 gives every
        // one of those the ordinary calling convention, so there is nothing for a second
        // instruction to do. `charged_event` recognises the call by name, which is what
        // makes this checkable.
        steps::Event::Spawn => Placement::ByInstruction,
        // `publish` and the one-step task operations are realized by instructions §3.9
        // still reserves. Calling these "by instruction" would be worse than wrong:
        // `charged_event` maps their instruction to `None`, so the placement check could
        // never be satisfied and the first correct lowering would be rejected as a charge
        // nobody pays for. Each moves across as its instruction arrives.
        // The one-step task operations are ordinary calls that `charged_event` recognises
        // by name, so a charge for one must sit in front of its call like any other.
        steps::Event::TaskOperation => Placement::ByInstruction,
        steps::Event::Publish => Placement::Reserved,
    }
}

/// Every place an instruction reads, with a word for the diagnostic.
fn reads(i: &Instr) -> Vec<(Place, &'static str)> {
    match i {
        Instr::Spawn { args, .. } => args.iter().map(|a| (a.word, "a spawn argument")).collect(),
        Instr::Field { base, .. } => vec![(*base, "the base")],
        Instr::Elem { base, index, .. } => vec![(*base, "the base"), (*index, "the index")],
        Instr::Shared { .. } | Instr::Load { .. } | Instr::NewText { .. } => Vec::new(),
        Instr::Copy { src, .. }
        | Instr::Move { src, .. }
        | Instr::Taken { src, .. }
        | Instr::Borrow { src, .. } => {
            vec![(*src, "the source")]
        }
        Instr::Nil { .. } | Instr::ProcOf { .. } => Vec::new(),
        Instr::Release { place, .. } => vec![(*place, "the place released")],
        Instr::Send {
            target, message, ..
        } => vec![(*target, "the queue"), (*message, "the message")],
        Instr::Publish {
            publisher, root, ..
        } => vec![(*publisher, "the publisher"), (*root, "the graph")],
        // `into` is read as well as written: the runtime releases what it held before it
        // assigns [7.6], so a place that was never written is one this would walk.
        Instr::Receive { inbox, into, .. } => {
            vec![(*inbox, "the inbox"), (*into, "the variable")]
        }
        Instr::Int { left, right, .. }
        | Instr::Dec { left, right, .. }
        | Instr::DecDiv { left, right, .. }
        | Instr::Compare { left, right, .. }
        | Instr::Same { left, right, .. } => {
            vec![(*left, "the left operand"), (*right, "the right operand")]
        }
        Instr::IntNeg { src, .. }
        | Instr::DecNeg { src, .. }
        | Instr::Rescale { src, .. }
        | Instr::ToInt { src, .. }
        | Instr::Not { src, .. } => vec![(*src, "the operand")],
        Instr::ByteCheck { place, .. } => vec![(*place, "the place checked")],
        Instr::New { .. } => Vec::new(),
        Instr::NewArray { length, .. } => vec![(*length, "the length")],
        Instr::Br { .. } => Vec::new(),
        Instr::BrIf { cond, .. } => vec![(*cond, "the condition")],
        Instr::Call { args, .. } | Instr::DeferRec { args, .. } => {
            args.iter().map(|a| (*a, "an argument")).collect()
        }
        Instr::CallP { callee, args, .. } => std::iter::once((*callee, "the callee"))
            .chain(args.iter().map(|a| (*a, "an argument")))
            .collect(),
        Instr::Ret { value } => value.iter().map(|v| (*v, "the result")).collect(),
        Instr::TryEnter { .. } | Instr::TryLeave { .. } | Instr::Raise { .. } | Instr::Reraise => {
            Vec::new()
        }
        Instr::Status { .. } => Vec::new(),
        Instr::Charge { .. } => Vec::new(),
        Instr::ChargeDyn { operand, .. } => vec![(*operand, "the operand priced")],
    }
}

/// Every place an instruction writes.
fn writes(i: &Instr) -> Vec<(Place, &'static str)> {
    match i {
        Instr::Copy { dst, .. }
        | Instr::Move { dst, .. }
        | Instr::Taken { dst, .. }
        | Instr::Borrow { dst, .. }
        | Instr::Nil { dst }
        | Instr::Load { dst, .. }
        | Instr::NewText { dst, .. }
        | Instr::Int { dst, .. }
        | Instr::IntNeg { dst, .. }
        | Instr::Dec { dst, .. }
        | Instr::DecDiv { dst, .. }
        | Instr::DecNeg { dst, .. }
        | Instr::Rescale { dst, .. }
        | Instr::ToInt { dst, .. }
        | Instr::Compare { dst, .. }
        | Instr::Same { dst, .. }
        | Instr::Not { dst, .. }
        | Instr::New { dst, .. }
        | Instr::NewArray { dst, .. }
        | Instr::Status { dst }
        | Instr::Spawn { dst, .. } => vec![(*dst, "the target")],
        Instr::Call { dst, .. } | Instr::CallP { dst, .. } => {
            dst.iter().map(|d| (*d, "the target")).collect()
        }
        // `release` writes `nil` back, and `byte.check` is a check on a place already
        // written, so neither may target a `share`.
        Instr::Release { place, .. } | Instr::ByteCheck { place, .. } => {
            vec![(*place, "the place")]
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Constants, Field, Handler, IntOp, Label, Module, Region, Share, Site, Slot};

    /// `List::sum(head: tap Node): int` — a traversal, which is the shape that forced
    /// records to be nominal (`ir.md` §8.1): `Node` holds a `ref Node`.
    ///
    /// Deliberately a *well-formed* program, unlike `binary`'s fixture, which exists to
    /// exercise the codec and is not verifiable. Each test below breaks one thing in a
    /// copy of this and asserts the fault.
    fn sum() -> Program {
        let mut types = Types::default();
        let int = types.intern(IrType::Int);
        let bool_ = types.intern(IrType::Bool);
        let node = types.declare_record("List", "Node");
        let noderef = types.intern(IrType::Ref(node));
        let nodetap = types.intern(IrType::Tap(node));
        types.define_record(
            node,
            vec![
                Field {
                    name: "value".to_owned(),
                    ty: int,
                    offset: 1,
                },
                Field {
                    name: "next".to_owned(),
                    ty: noderef,
                    offset: 2,
                },
            ],
        );
        let mut constants = Constants::default();
        let zero = constants.intern(Constant::Int(0));

        let slot = |ty, parameter| Slot {
            ty,
            owns: false,
            // `tap Node`, `int` and `bool`: none of them owns a reference, so none of
            // them borrows one either.
            borrows: false,
            parameter,
        };
        let proc = Procedure {
            module: "List".to_owned(),
            name: "sum".to_owned(),
            slots: vec![
                slot(nodetap, true),  // 0: head
                slot(int, false),     // 1: total
                slot(nodetap, false), // 2: cur
                slot(bool_, false),   // 3: a condition
                slot(nodetap, false), // 4: nil, to compare against
            ],
            params: 1,
            result: Some(int),
            places: 2,
            blocks: vec![
                Block {
                    label: Label(0),
                    instrs: vec![
                        Instr::Charge {
                            steps: 1,
                            event: steps::Event::ProcedureEntry,
                        },
                        Instr::Load {
                            dst: Place::Slot(1),
                            constant: zero,
                        },
                        Instr::Copy {
                            dst: Place::Slot(2),
                            src: Place::Slot(0),
                        },
                        Instr::Br { to: Label(1) },
                    ],
                },
                Block {
                    label: Label(1),
                    instrs: vec![
                        Instr::Nil {
                            dst: Place::Slot(4),
                        },
                        Instr::Same {
                            dst: Place::Slot(3),
                            left: Place::Slot(2),
                            right: Place::Slot(4),
                        },
                        Instr::Not {
                            dst: Place::Slot(3),
                            src: Place::Slot(3),
                        },
                        Instr::BrIf {
                            cond: Place::Slot(3),
                            then_to: Label(2),
                            else_to: Label(3),
                        },
                    ],
                },
                Block {
                    label: Label(2),
                    instrs: vec![
                        Instr::Charge {
                            steps: 1,
                            event: steps::Event::TapReach,
                        },
                        Instr::Field {
                            dst: 0,
                            base: Place::Slot(2),
                            index: 0,
                            through: Through::Tap,
                            site: Site(0),
                        },
                        Instr::Int {
                            op: IntOp::Add,
                            dst: Place::Slot(1),
                            left: Place::Slot(1),
                            right: Place::Computed(0),
                            site: Site(1),
                        },
                        Instr::Charge {
                            steps: 1,
                            event: steps::Event::TapReach,
                        },
                        Instr::Field {
                            dst: 1,
                            base: Place::Slot(2),
                            index: 1,
                            through: Through::Tap,
                            site: Site(0),
                        },
                        Instr::Taken {
                            dst: Place::Slot(2),
                            src: Place::Computed(1),
                        },
                        Instr::Br { to: Label(1) },
                    ],
                },
                Block {
                    label: Label(3),
                    instrs: vec![Instr::Ret {
                        value: Some(Place::Slot(1)),
                    }],
                },
            ],
            regions: vec![],
            defers: 0,
            sites: vec!["cur.value".to_owned(), "total + cur.value".to_owned()],
        };

        Program {
            types,
            constants,
            modules: vec![Module {
                name: "List".to_owned(),
                shares: vec![],
                procedures: vec![proc],
                exceptions: vec!["Empty".to_owned()],
            }],
            main: "List".to_owned(),
            options: crate::options::Options::default(),
        }
    }

    /// The body of `List::sum`, for a test that wants to break one instruction.
    fn body(p: &mut Program, block: usize) -> &mut Vec<Instr> {
        &mut p.modules[0].procedures[0].blocks[block].instrs
    }

    fn faults(p: &Program) -> String {
        verify(p)
            .iter()
            .map(|f| f.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn rejects(p: &Program, wanted: &str) {
        let got = faults(p);
        assert!(
            got.contains(wanted),
            "expected a fault mentioning {wanted:?}, got:\n{got}"
        );
    }

    #[test]
    fn a_well_formed_program_verifies() {
        assert_eq!(verify(&sum()), vec![], "the fixture must itself be clean");
    }

    #[test]
    fn the_fixture_survives_the_artifact() {
        // The two halves of ADR-008 together: a program that verifies, written and read
        // back, still verifies and still writes the same bytes.
        let p = sum();
        let bytes = super::super::binary::write(&p);
        let back = super::super::binary::read(&bytes).expect("reads back");
        assert_eq!(verify(&back), vec![]);
        assert_eq!(super::super::binary::write(&back), bytes);
    }

    // -- §8.1 ------------------------------------------------------------

    #[test]
    fn a_type_id_past_the_table_is_rejected() {
        let mut p = sum();
        let n = p.types.len() as u32;
        p.modules[0].procedures[0].slots[1].ty = TypeId(n + 3);
        rejects(&p, "past the table's end");
    }

    #[test]
    fn a_record_that_holds_itself_by_value_is_rejected() {
        // The reason the check exists: such a type is infinitely large, so [8.4] has no
        // size for it — and `units` would not return.
        let mut p = sum();
        let node = TypeId(2);
        let fields = match p.types.get(node) {
            IrType::Record { fields, .. } => fields.clone(),
            other => panic!("expected the record, found {other:?}"),
        };
        let mut bad = fields;
        bad[1].ty = node; // `next: Node`, by value, rather than `ref Node`.
        p.types.define_record(node, bad);
        rejects(&p, "hold it by value");
    }

    #[test]
    fn a_record_holding_a_reference_to_itself_is_fine() {
        // The ordinary case, and the one that made records nominal.
        let p = sum();
        assert!(matches!(p.types.get(TypeId(3)), IrType::Ref(_)));
        assert_eq!(verify(&p), vec![]);
    }

    // -- §8.2 ------------------------------------------------------------

    #[test]
    fn a_place_register_does_not_cross_a_block_boundary() {
        let mut p = sum();
        // Read in block 3 a place that block 2 defined.
        body(&mut p, 3)[0] = Instr::Ret {
            value: Some(Place::Computed(0)),
        };
        rejects(&p, "does not define before here");
    }

    #[test]
    fn a_slot_past_the_frame_is_rejected() {
        let mut p = sum();
        body(&mut p, 3)[0] = Instr::Ret {
            value: Some(Place::Slot(99)),
        };
        rejects(&p, "but the frame has 5 slots");
    }

    #[test]
    fn a_write_to_a_share_is_rejected() {
        // [4.2]: a `share` value is read-only, and its own place is the one place whose
        // read-only-ness the program text fixes (ir.md §8.2).
        let mut p = sum();
        let ty = p.types.intern(IrType::Int);
        let init = Procedure {
            module: "List".to_owned(),
            name: "Limit$init".to_owned(),
            slots: vec![],
            params: 0,
            result: None,
            places: 0,
            blocks: vec![Block {
                label: Label(0),
                instrs: vec![Instr::Ret { value: None }],
            }],
            regions: vec![],
            defers: 0,
            sites: vec![],
        };
        p.modules[0].shares.push(Share {
            name: "Limit".to_owned(),
            ty,
            init,
        });
        let instrs = body(&mut p, 0);
        instrs.insert(
            0,
            Instr::Shared {
                dst: 0,
                module: "List".to_owned(),
                index: 0,
            },
        );
        instrs.insert(
            1,
            Instr::Copy {
                dst: Place::Computed(0),
                src: Place::Slot(1),
            },
        );
        rejects(&p, "read-only [4.2]");
    }

    #[test]
    fn selecting_through_the_wrong_kind_of_reference_is_rejected() {
        // Not a nit: a selector through a `tap` costs a step and one through a `ref`
        // costs none [8.4], so getting it wrong moves where the task yields.
        let mut p = sum();
        match &mut body(&mut p, 2)[1] {
            Instr::Field { through, .. } => *through = Through::Ref,
            other => panic!("expected the field selector, found {other:?}"),
        }
        rejects(&p, "moves where the task yields");
    }

    #[test]
    fn a_field_index_past_the_record_is_rejected() {
        let mut p = sum();
        match &mut body(&mut p, 2)[1] {
            Instr::Field { index, .. } => *index = 7,
            other => panic!("expected the field selector, found {other:?}"),
        }
        rejects(&p, "which has 2 fields");
    }

    // -- §8.3 ------------------------------------------------------------

    #[test]
    fn a_slot_map_that_disagrees_with_its_type_is_rejected() {
        let mut p = sum();
        p.modules[0].procedures[0].slots[2].owns = true;
        rejects(&p, "the release walk reads this map");
    }

    #[test]
    fn a_parameter_marked_as_owning_is_rejected() {
        // [7.2]: a parameter borrows. Marked as an owner, the release walk would free
        // the caller's object.
        let mut p = sum();
        let owner = p.types.intern(IrType::Ref(TypeId(2)));
        p.modules[0].procedures[0].slots[0].ty = owner;
        p.modules[0].procedures[0].slots[0].owns = true;
        rejects(&p, "released by the caller");

        // A borrowing temporary is neither a parameter nor an owner — the third state
        // the slot map needs (A-010). It must verify.
        let mut p = sum();
        p.modules[0].procedures[0].slots.push(Slot {
            ty: owner,
            owns: false,
            borrows: true,
            parameter: false,
        });
        assert_eq!(verify(&p), vec![]);

        // And the flag is about `owns_storage`, not about holding any reference: a
        // `tap` owns nothing, so marking one as borrowing says nothing true.
        let mut p = sum();
        p.modules[0].procedures[0].slots[2].borrows = true;
        rejects(&p, "owns no storage");
    }

    #[test]
    fn a_parameter_count_past_the_slots_is_rejected() {
        let mut p = sum();
        p.modules[0].procedures[0].params = 9;
        rejects(&p, "only 5 slots");
    }

    // -- §8.4 ------------------------------------------------------------

    #[test]
    fn narrowing_into_a_byte_place_needs_its_check() {
        // A `byte` local and a copy into it from the `int` accumulator: the shape
        // `b := n` lowers to, and the one [7.3] will not let wrap.
        let narrowing = |guarded: bool| {
            let mut p = sum();
            let byte = p.types.intern(IrType::Byte);
            let proc = &mut p.modules[0].procedures[0];
            proc.slots.push(Slot {
                ty: byte,
                owns: false,
                borrows: false,
                parameter: false,
            });
            let dst = Place::Slot(proc.slots.len() as u32 - 1);
            let src = Place::Slot(1);
            let instrs = &mut proc.blocks[3].instrs;
            instrs.insert(0, Instr::Copy { dst, src });
            if guarded {
                instrs.insert(
                    0,
                    Instr::ByteCheck {
                        place: src,
                        site: Site(0),
                    },
                );
            }
            p
        };
        assert_eq!(verify(&narrowing(true)), vec![]);
        rejects(&narrowing(false), "without a `bytecheck`");

        // The check has to name the value being narrowed, not some other place: guarding
        // `b := n` by checking `b` proves nothing.
        let mut p = narrowing(false);
        let instrs = &mut p.modules[0].procedures[0].blocks[3].instrs;
        let other = Place::Slot(0);
        instrs.insert(
            0,
            Instr::ByteCheck {
                place: other,
                site: Site(0),
            },
        );
        rejects(&p, "without a `bytecheck`");

        // And a copy that does not narrow needs nothing: a `byte` place cannot hold a
        // value out of range, so byte-to-byte is free of the check.
        let mut p = sum();
        let byte = p.types.intern(IrType::Byte);
        let proc = &mut p.modules[0].procedures[0];
        proc.slots.push(Slot {
            ty: byte,
            owns: false,
            borrows: false,
            parameter: false,
        });
        proc.slots.push(Slot {
            ty: byte,
            owns: false,
            borrows: false,
            parameter: false,
        });
        let n = proc.slots.len() as u32;
        proc.blocks[3].instrs.insert(
            0,
            Instr::Copy {
                dst: Place::Slot(n - 2),
                src: Place::Slot(n - 1),
            },
        );
        assert_eq!(verify(&p), vec![]);
    }

    #[test]
    fn a_tap_dereference_needs_its_one_step_charge_first() {
        // The fixture walks a list through a `tap`, so both dereferences are charged.
        assert_eq!(verify(&sum()), vec![]);

        // Drop the charge before the first one.
        let mut p = sum();
        p.modules[0].procedures[0].blocks[2].instrs.remove(0);
        rejects(&p, "reaching a field or element through a `tap`");

        // The same event through a `ref` is free, because a borrow or an owner cannot be
        // stale [7.6]. This is the half that matters: a verifier demanding the charge
        // unconditionally would price work nobody does. §8.2 already ties `through` to
        // the base's type, so the walk has to be rebuilt as a borrow to test it — the
        // slot becomes a `ref Node` parameter, which borrows and so owns nothing.
        let mut p = sum();
        let borrowed = p.types.intern(IrType::Ref(TypeId(2)));
        {
            let proc = &mut p.modules[0].procedures[0];
            proc.slots[2].ty = borrowed;
            proc.slots[2].borrows = true;
            let instrs = &mut proc.blocks[2].instrs;
            instrs.retain(|i| !matches!(i, Instr::Charge { .. }));
            for i in instrs.iter_mut() {
                match i {
                    Instr::Field { through, .. } => *through = Through::Ref,
                    // `taken` makes a tap; walking a borrow re-borrows [7.2].
                    Instr::Taken { dst, src } => {
                        *i = Instr::Borrow {
                            dst: *dst,
                            src: *src,
                            site: Site(0),
                        }
                    }
                    _ => {}
                }
            }
            // The `borrow` is itself a priced conversion, so it keeps a charge.
            let at = instrs
                .iter()
                .position(|i| matches!(i, Instr::Borrow { .. }))
                .expect("the borrow");
            instrs.insert(
                at,
                Instr::Charge {
                    steps: 1,
                    event: steps::Event::TapConvert,
                },
            );
        }
        assert_eq!(verify(&p), vec![], "two `ref` dereferences cost nothing");

        // And the charge has to be *immediately* before: a task whose budget runs out
        // must park at the charge, not after the dereference it paid for.
        let mut p = sum();
        let instrs = &mut p.modules[0].procedures[0].blocks[2].instrs;
        instrs.swap(0, 1);
        rejects(&p, "immediately before it");
    }

    #[test]
    fn a_site_past_the_table_is_rejected() {
        let mut p = sum();
        match &mut body(&mut p, 2)[2] {
            Instr::Int { site, .. } => *site = Site(5),
            other => panic!("expected the add, found {other:?}"),
        }
        rejects(&p, "the site table has 2 entries");
    }

    #[test]
    fn a_charge_must_agree_with_the_row_it_names() {
        // Every constant row of [8.4] costs exactly 1, so any other number means a cost
        // was computed where it should have been looked up.
        let mut p = sum();
        body(&mut p, 0)[0] = Instr::Charge {
            steps: 0,
            event: steps::Event::ProcedureEntry,
        };
        rejects(&p, "which [8.4] prices at 1");

        // A limb count cannot be charged as a constant: the constant would be a guess,
        // and the two compilers would have to guess alike.
        let mut p = sum();
        body(&mut p, 0)[0] = Instr::Charge {
            steps: 1,
            event: steps::Event::FixedAddSub,
        };
        rejects(&p, "prices at run time");

        // A copy price *may* be a constant, where the graph is fixed by the text — but
        // never zero, since the table charges a step per object and every site makes one.
        let mut p = sum();
        body(&mut p, 0)[0] = Instr::Charge {
            steps: 0,
            event: steps::Event::CopyPrice,
        };
        rejects(&p, "charges nothing");

        // And the reverse: a constant row priced at run time.
        let mut p = sum();
        body(&mut p, 0)[0] = Instr::ChargeDyn {
            event: steps::Event::ProcedureEntry,
            operand: Place::Slot(0),
            right: None,
        };
        rejects(&p, "gives it the constant 1");
    }

    #[test]
    fn a_charge_for_a_reserved_row_is_rejected() {
        // `publish` has no instruction yet (§3.9), so no artifact can contain its charge.
        // This was once the opposite of a rejection and still wrong: it was marked "placed
        // by its instruction", and since `charged_event` maps `Call` to `None` the
        // placement check could never be satisfied — the first correct lowering would have
        // been rejected.
        //
        // `spawn` and the one-step task operations have left this list. Each is realized by
        // a call, and `charged_event` recognises them by name: `spawn` because it is a
        // library procedure, and the thirteen of [8.4]'s row from `steps::TASK_OPERATIONS`
        // — one list, so a new one cannot be added to the library and left uncharged.
        let event = steps::Event::Publish;
        let mut p = sum();
        body(&mut p, 2).insert(0, Instr::Charge { steps: 1, event });
        rejects(&p, "reserved for a later phase");
    }

    #[test]
    fn a_charge_nobody_pays_for_is_rejected() {
        // The converse of requiring the charge: a charge for a placed event that is not
        // followed by that event moves the yield point exactly as a missing one does.
        let mut p = sum();
        body(&mut p, 2).insert(
            0,
            Instr::Charge {
                steps: 1,
                event: steps::Event::TapReach,
            },
        );
        rejects(&p, "the instruction after it is not that event");

        // A statement charge is *not* placed that way — it sits at the head of a
        // statement, which is many instructions — so the same insertion is legal.
        let mut p = sum();
        body(&mut p, 2).insert(
            0,
            Instr::Charge {
                steps: 1,
                event: steps::Event::Statement,
            },
        );
        assert_eq!(verify(&p), vec![]);
    }

    #[test]
    fn a_decimal_operation_needs_its_dynamic_charge_first() {
        let mut p = sum();
        let fx = p.types.intern(IrType::Fixed {
            precision: 19,
            scale: 2,
        });
        p.modules[0].procedures[0].slots[1].ty = fx;
        // A decimal's limbs are an object, so the slot map says a release walk must look
        // here -- `owns_storage`, not `owns_references` (abi §11.1).
        p.modules[0].procedures[0].slots[1].owns = true;
        // A separate destination, since a decimal operation may not write into an operand
        // it is about to read: slot 5.
        p.modules[0].procedures[0].slots.push(Slot {
            ty: fx,
            owns: true,
            borrows: false,
            parameter: false,
        });
        let instrs = body(&mut p, 2);
        instrs[2] = Instr::Dec {
            op: DecOp::Mul,
            dst: Place::Slot(5),
            left: Place::Slot(1),
            right: Place::Slot(1),
            site: Site(1),
        };
        rejects(&p, "`fixed` multiply or divide");

        // With the charge in front of it, it passes.
        let instrs = body(&mut p, 2);
        instrs.insert(
            2,
            Instr::ChargeDyn {
                event: steps::Event::FixedMulDiv,
                operand: Place::Slot(1),
                right: Some(Place::Slot(1)),
            },
        );
        assert_eq!(verify(&p), vec![]);
    }

    #[test]
    fn a_dynamic_charge_must_name_the_operands_it_pays_for() {
        // The row was checked and the operands were not, so a charge could be priced
        // over any place at all: `chargedyn release s9` in front of `release s3`
        // verified. The row is then right and the number of steps wrong, which is the
        // same failure as charging the wrong row.
        //
        // `charged` builds `sum()` with a `fixed` multiply whose charge names `operand`
        // and `right`; the multiply itself always uses slot 1 for both.
        let charged = |operand, right| {
            let mut p = sum();
            let fx = p.types.intern(IrType::Fixed {
                precision: 19,
                scale: 2,
            });
            p.modules[0].procedures[0].slots[1].ty = fx;
            // A decimal's limbs are an object, so the slot map says a release walk must look
            // here -- `owns_storage`, not `owns_references` (abi §11.1).
            p.modules[0].procedures[0].slots[1].owns = true;
            // A separate destination, since a decimal operation may not write into an operand
            // it is about to read: slot 5.
            p.modules[0].procedures[0].slots.push(Slot {
                ty: fx,
                owns: true,
                borrows: false,
                parameter: false,
            });
            let instrs = body(&mut p, 2);
            instrs[2] = Instr::Dec {
                op: DecOp::Mul,
                dst: Place::Slot(5),
                left: Place::Slot(1),
                right: Place::Slot(1),
                site: Site(1),
            };
            instrs.insert(
                2,
                Instr::ChargeDyn {
                    event: steps::Event::FixedMulDiv,
                    operand,
                    right: Some(right),
                },
            );
            p
        };

        assert_eq!(verify(&charged(Place::Slot(1), Place::Slot(1))), vec![]);
        // The left operand is someone else's place.
        rejects(
            &charged(Place::Slot(0), Place::Slot(1)),
            "over operands the instruction it pays for does not use",
        );
        // And the right one, which was not carried at all before: [8.4] prices a multiply
        // by "the product of the operands' limb counts", so a charge naming the left
        // operand twice prices the wrong multiplication.
        rejects(
            &charged(Place::Slot(1), Place::Slot(0)),
            "over operands the instruction it pays for does not use",
        );
    }

    #[test]
    fn the_charge_must_be_the_matching_kind() {
        let mut p = sum();
        let instrs = body(&mut p, 2);
        instrs[2] = Instr::NewArray {
            dst: Place::Slot(2),
            element: TypeId(0),
            length: Place::Slot(1),
            site: Site(1),
        };
        instrs.insert(
            2,
            Instr::ChargeDyn {
                event: steps::Event::FixedAddSub,
                operand: Place::Slot(1),
                right: Some(Place::Slot(1)),
            },
        );
        rejects(&p, "which [8.4] charges: it needs that charge");
    }

    // -- §8.5 ------------------------------------------------------------

    #[test]
    fn a_block_without_a_terminator_is_rejected() {
        let mut p = sum();
        body(&mut p, 3).clear();
        rejects(&p, "does not end with a terminator");
    }

    #[test]
    fn an_instruction_after_a_terminator_is_rejected() {
        let mut p = sum();
        body(&mut p, 3).push(Instr::Status {
            dst: Place::Slot(0),
        });
        rejects(&p, "with 1 after it");
    }

    #[test]
    fn a_branch_to_a_label_no_block_has_is_rejected() {
        let mut p = sum();
        body(&mut p, 0)[3] = Instr::Br { to: Label(42) };
        rejects(&p, "which no block has");
    }

    #[test]
    fn two_blocks_with_one_label_are_rejected() {
        let mut p = sum();
        p.modules[0].procedures[0].blocks[3].label = Label(2);
        rejects(&p, "share the label 2");
    }

    #[test]
    fn a_region_left_out_of_order_is_rejected() {
        let mut p = sum();
        p.modules[0].procedures[0].regions = vec![
            Region {
                handlers: vec![Handler {
                    exceptions: vec![("List".to_owned(), "Empty".to_owned())],
                    to: Label(3),
                }],
            },
            Region {
                handlers: vec![Handler {
                    exceptions: vec![],
                    to: Label(3),
                }],
            },
        ];
        let instrs = body(&mut p, 0);
        instrs.insert(0, Instr::TryEnter { region: 0 });
        instrs.insert(1, Instr::TryEnter { region: 1 });
        instrs.insert(2, Instr::TryLeave { region: 0 });
        rejects(&p, "while region 1 is the innermost open one");
    }

    #[test]
    fn a_block_reached_with_two_different_region_stacks_is_rejected() {
        // The check that needs a walk rather than a local rule: block 1 is the loop
        // head, entered once from block 0 and once from block 2, so opening a region on
        // only one of those paths is a fault at the join, not at either branch.
        let mut p = sum();
        p.modules[0].procedures[0].regions = vec![Region {
            handlers: vec![Handler {
                exceptions: vec![],
                to: Label(3),
            }],
        }];
        body(&mut p, 0).insert(0, Instr::TryEnter { region: 0 });
        rejects(&p, "on one path and");
    }

    #[test]
    fn a_region_still_open_at_a_return_is_rejected() {
        let mut p = sum();
        p.modules[0].procedures[0].regions = vec![Region {
            handlers: vec![Handler {
                exceptions: vec![],
                to: Label(3),
            }],
        }];
        // In the exit block, so that no join sees two different stacks — that is the
        // other test's job, and it would otherwise be reported first.
        body(&mut p, 3).insert(0, Instr::TryEnter { region: 0 });
        rejects(&p, "still open");
    }

    #[test]
    fn a_nameless_handler_that_is_not_last_is_rejected() {
        let mut p = sum();
        p.modules[0].procedures[0].regions = vec![Region {
            handlers: vec![
                Handler {
                    exceptions: vec![],
                    to: Label(3),
                },
                Handler {
                    exceptions: vec![("List".to_owned(), "Empty".to_owned())],
                    to: Label(3),
                },
            ],
        }];
        rejects(&p, "[5.2] requires it last");
    }

    // -- §8.6 ------------------------------------------------------------

    #[test]
    fn a_call_to_a_procedure_that_does_not_exist_is_rejected() {
        let mut p = sum();
        body(&mut p, 2)[0] = Instr::Call {
            dst: None,
            module: "List".to_owned(),
            name: "nowhere".to_owned(),
            args: vec![],
            site: Site(0),
        };
        rejects(&p, "which the program does not define");
    }

    #[test]
    fn an_undeclared_exception_is_rejected() {
        // The report formats these names from the module table (ir.md §6.1), so a name
        // with nothing behind it is a report that cannot be printed.
        let mut p = sum();
        body(&mut p, 3)[0] = Instr::Raise {
            module: "List".to_owned(),
            name: "Nope".to_owned(),
            site: Site(0),
        };
        rejects(&p, "neither predefined nor declared");

        // A predefined one needs no declaration [7.5], and is written with no module.
        body(&mut p, 3)[0] = Instr::Raise {
            module: String::new(),
            name: "Overflow".to_owned(),
            site: Site(0),
        };
        assert_eq!(verify(&p), vec![]);
    }

    #[test]
    fn a_main_module_that_is_not_in_the_program_is_rejected() {
        let mut p = sum();
        p.main = "Absent".to_owned();
        rejects(&p, "is named as the main module");
    }

    #[test]
    fn a_snippet_with_a_line_break_is_rejected() {
        // ir.md §6.2: the report is line-oriented, so this would corrupt the
        // `called from:` chain rather than merely look wrong.
        let mut p = sum();
        p.modules[0].procedures[0].sites[0] = "total +\n  x".to_owned();
        rejects(&p, "contains a line break");
    }

    #[test]
    fn a_snippet_that_is_not_collapsed_is_rejected() {
        let mut p = sum();
        p.modules[0].procedures[0].sites[0] = "total  +  x".to_owned();
        rejects(&p, "collapses every run of whitespace");
        p.modules[0].procedures[0].sites[0] = " total + x".to_owned();
        rejects(&p, "is not trimmed");
    }

    #[test]
    fn a_procedure_in_the_wrong_module_is_rejected() {
        let mut p = sum();
        p.modules[0].procedures[0].module = "Other".to_owned();
        rejects(&p, "says it belongs to Other");
    }

    #[test]
    fn a_fixed_constant_with_a_leading_zero_is_rejected() {
        // Canonical form: two spellings of one value would be two artifacts for one
        // program (ir.md §7).
        let mut p = sum();
        p.constants.intern(Constant::Fixed {
            negative: false,
            digits: "0150".to_owned(),
            scale: 2,
        });
        rejects(&p, "have a leading zero");
    }

    #[test]
    fn a_negative_zero_constant_is_rejected() {
        // The same invariant, for the one value with a sign to spell twice. After the
        // leading-zero rule a zero magnitude can only be `"0"`, so `-0` and `0` would be
        // two spellings of one value, and `verify` is the boundary for arbitrary bytes
        // rather than for what `almc0` happens to emit.
        let mut p = sum();
        p.constants.intern(Constant::Fixed {
            negative: true,
            digits: "0".to_owned(),
            scale: 2,
        });
        rejects(&p, "a negative zero");

        // A positive zero is the canonical spelling and stays legal.
        let mut p = sum();
        p.constants.intern(Constant::Fixed {
            negative: false,
            digits: "0".to_owned(),
            scale: 2,
        });
        assert_eq!(verify(&p), vec![]);
    }
}
