//! The runtime ABI: what `almbe` emits against and `almrt` implements.
//!
//! `documentation/abi.md` is normative; this module is the machine-readable half, and
//! the tests at the bottom read that document so the two cannot drift apart.
//!
//! It lives in `alm-core` for the same reason the IR and the step table do: the backend
//! and the runtime must not be able to disagree. A duplicated offset here is a wild
//! store, and a duplicated slot *kind* is a released borrow — the caller's object freed
//! while the caller still holds it, which is the worst single mistake available in this
//! design.
//!
//! Bracketed section numbers point into `documentation/language_reference.md`;
//! `ir §4` and the like point into `documentation/ir.md`.

/// A machine word on the one target ADR-001 fixes: x86-64 Linux, System V.
///
/// Not the same thing as [8.4]'s *unit*, which happens also to be 64 bits (A-002). The
/// unit prices the program and is observable through `OutOfMemory`; the word describes
/// the machine. They are equal for the one-word types and differ for `byte`, which [8.4]
/// counts as an eighth of a unit inside an array and which gets a whole word as a frame
/// slot. Keeping the two names apart is what stops a layout choice from being observable.
pub const WORD: u64 = 8;

/// The task block of `abi.md` §2. One per task, including pseudo-task 0 [4.2].
pub mod task {
    /// The step balance [8.4]. **Signed**, and first because it is touched at every
    /// charge site, which is more often than every other field together.
    pub const STEPS: u64 = 0;
    /// The innermost live frame, or null (ir §6.3).
    pub const FRAMES: u64 = 8;
    /// Live size in units [8.5.1].
    pub const LIVE: u64 = 16;
    /// The memory limit in units, from `--memory` [8.9].
    pub const LIMIT: u64 = 24;
    /// Frames entered, against `--depth` [8.9].
    pub const DEPTH: u64 = 32;
    /// The task number [8.6]; 0 for an initializer [4.2].
    pub const NUMBER: u64 = 40;
    /// Bit 0: the task is closing [8.11]. Bit 1: `--strict-steps` [8.4]. Bit 2: a deferred
    /// call is running [8.11].
    pub const FLAGS: u64 = 48;
    /// The exception now in flight ([`super::exception_id`]), meaningful only while a
    /// status of 1 is propagating.
    ///
    /// A field and not an entry point: the handler dispatch reads it on the failure path
    /// of nearly every instruction, where a call would be a call LLVM cannot see through
    /// on a path that is otherwise a load and a compare (`abi.md` §2).
    pub const INFLIGHT: u64 = 56;
    /// Four bytes of padding follow `inflight`.
    pub const SIZE: u64 = 64;

    /// `flags` bit 0 — the task is closing [8.11].
    pub const FLAG_CLOSING: u64 = 1;
    /// `flags` bit 1 — `--strict-steps` is on, so a spent budget raises `OutOfSteps`
    /// instead of parking [8.4].
    pub const FLAG_STRICT_STEPS: u64 = 2;
    /// `flags` bit 2 — a deferred call is running, so an interruption point inside it does
    /// not raise `Closed` [8.11]: "An interruption point inside a deferred call never
    /// raises `Closed`, so clean-up can block."
    ///
    /// Set by generated code and read by the runtime, which is the only arrangement
    /// available: whether a call is a deferred one is a property of the *path* through the
    /// procedure, which the compiler knows and the runtime cannot see. A counter rather
    /// than a flag is not needed -- a deferred call that defers is still inside this one.
    pub const FLAG_TEARDOWN: u64 = 4;
}

/// The frame header of `abi.md` §3. The slots follow it.
pub mod frame {
    /// The caller's frame, so the report chain is a list walk (ir §6.3).
    pub const PREV: u64 = 0;
    /// The static descriptor, [`super::desc`].
    pub const DESC: u64 = 8;
    /// The site being evaluated, updated before anything that can raise. This is what
    /// makes a report name the failing *expression* [7.5] and not the procedure.
    pub const SITE: u64 = 16;
    /// Four bytes of padding follow `site`, so the slots stay word-aligned.
    pub const WORDS: u64 = 24;
}

/// The static per-procedure descriptor of `abi.md` §4.
pub mod desc {
    pub const MODULE: u64 = 0;
    pub const NAME: u64 = 8;
    /// Words of slot storage, which is what the frame's own live size counts.
    pub const WORDS: u64 = 16;
    pub const SLOTS: u64 = 20;
    /// `{ i32 word, i32 kind }` per slot — see [`super::SlotKind`].
    pub const SLOT_MAP: u64 = 24;
    /// `{ ptr text }` per site (ir §6): the snippet, and no line or column.
    ///
    /// A span cannot satisfy [7.5] — it resolves only against a source file that is gone
    /// at run time — which is why the text is carried at all, and a line number beside it
    /// would be a coordinate into nothing the artifact holds (`abi.md` §4).
    pub const SITES: u64 = 32;
    pub const SIZE: u64 = 40;
}

/// The run-time id of an exception (`abi.md` §6.1).
///
/// Predefined first, in [7.5]'s order, then the declared ones in module order and within
/// a module in declaration order. `None` for a name the program does not declare.
///
/// Canonical, because the number is in the generated code on *both* sides: `alm_raise`
/// takes it and every handler dispatch compares against it. Two compilers that numbered
/// differently would emit artifacts that pass the fixpoint comparison and still disagree
/// about which handler runs.
pub fn exception_id(program: &crate::ir::Program, module: &str, name: &str) -> Option<u32> {
    let predefined = crate::Predefined::ALL.len() as u32;
    if (module.is_empty() || module == "std")
        && let Some(p) = crate::Predefined::from_name(name)
    {
        return Some(p.index() as u32);
    }
    let mut next = predefined;
    for m in &program.modules {
        for declared in &m.exceptions {
            if m.name == module && declared == name {
                return Some(next);
            }
            next += 1;
        }
    }
    None
}

/// How many ids the program uses, predefined included.
pub fn exception_count(program: &crate::ir::Program) -> u32 {
    crate::Predefined::ALL.len() as u32
        + program
            .modules
            .iter()
            .map(|m| m.exceptions.len() as u32)
            .sum::<u32>()
}

/// What the release walk does with a slot (`abi.md` §4).
///
/// The numbers are in the artifact's generated data, so they are as fixed as an opcode.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum SlotKind {
    /// Holds no references at all. Skipped.
    Plain = 0,
    /// An owning reference [7.6]: released, then the word zeroed so that the release is
    /// idempotent (ir §3.2).
    Owns = 1,
    /// A borrow [7.2] or a `tap` [7.6]. **Never released.** Releasing one frees the
    /// caller's object, or an object someone else owns, while they still hold it.
    Borrows = 2,
    /// A record or fixed-length array that contains references. Walked by its own type
    /// descriptor rather than by this table, because the shape is recursive.
    Aggregate = 3,
    /// A `view of R` word [8.12]. Copied verbatim like `Plain` -- "`reply` and `view`
    /// values are copied by identity" [8.2] -- and *noticed*, because clause (d) charges
    /// "the set of tasks that were given it, by a message or a `spawn` argument". A copy
    /// that could not tell a view word from an `int` would never record the receiver as a
    /// holder, and the view would cost nobody anything once its owner ended.
    ViewWord = 4,
}

impl SlotKind {
    /// The kind for a slot of the IR's slot map.
    ///
    /// `owns` and `borrows` are the IR's two flags (ir §4), and the verifier already
    /// holds them to "a parameter never owns" and "borrows implies it holds references".
    pub const fn of(owns: bool, borrows: bool, aggregate: bool) -> SlotKind {
        match (owns, borrows, aggregate) {
            (true, _, true) => SlotKind::Aggregate,
            (true, _, false) => SlotKind::Owns,
            (false, true, _) => SlotKind::Borrows,
            (false, false, _) => SlotKind::Plain,
        }
    }
}

/// The status an Alúma procedure returns (`abi.md` §6, ADR-006).
///
/// Two values and no more: the exception's identity lives in the task's in-flight
/// record, which ADR-006 needs anyway so that the report chain can be captured at the
/// raise. A status wide enough to name the exception would be a second place to read the
/// identity from, and the two could disagree.
pub mod status {
    /// Returned normally.
    pub const OK: i32 = 0;
    /// An exception is in flight; the caller branches to its handler or its exit path.
    pub const RAISED: i32 = 1;
}

/// The symbols generated code may call (`abi.md` §7). Nothing else.
/// What a `spawn` argument's word is (§12.4), as the `kind` field holds it.
pub mod spawn {
    /// A scalar, a `reply` or a `view`: the word is passed through.
    pub const WORD: i64 = 0;
    /// A `mailbox of R`: a word, and the new task becomes a holder of the task it names
    /// [8.10].
    pub const MAILBOX: i64 = 1;
    /// A `ref R`: the graph is copied through the descriptor in the same entry.
    pub const GRAPH: i64 = 2;
    /// A `view of R`: the word is passed through and the new task is recorded as a holder
    /// of the view [8.12].
    pub const VIEW: i64 = 4;
    /// A `File`, a `Listener` or a `publisher of R`: the word is passed through and the
    /// caller's place is cleared, which is [8.1]'s move. The runtime clears it, because
    /// "the variable becomes `nil` when the call succeeds" and only the runtime knows
    /// whether it did.
    pub const MOVED: i64 = 3;
}

pub mod sym {
    /// `() -> ptr` — the current task block.
    pub const TASK: &str = "alm_task";
    /// `(ptr frame) -> i32` — push a frame; `StackOverflow` past `--depth` [8.9].
    pub const ENTER: &str = "alm_enter";
    /// `(ptr frame) -> void` — pop a frame and uncount its storage.
    pub const LEAVE: &str = "alm_leave";
    /// `(i64 steps) -> i32` — subtract and test; non-zero means the caller must yield.
    pub const CHARGE: &str = "alm_charge";
    /// `(i64 steps) -> void` — spend the budget without raising or parking [8.4].
    ///
    /// For the charges of a frame's teardown. A raise there has nowhere coherent to go:
    /// the frame is being dismantled, and a second exception over the one in flight
    /// replaces it.
    pub const CHARGE_QUIET: &str = "alm_charge_quiet";
    /// `(ptr type, i64 n) -> ptr` — allocate; `n` is a length, 0 for a record.
    pub const NEW: &str = "alm_new";
    /// `(ptr place, ptr type) -> i64` — release a graph, returning the objects freed,
    /// which is what [8.4] prices the release by.
    pub const RELEASE: &str = "alm_release";
    /// `(ptr place, ptr type) -> i64` — release the references *inside* storage the
    /// caller holds, without freeing the storage: slot kind 3, an inline record or
    /// fixed-length array [7.6].
    pub const RELEASE_INLINE: &str = "alm_release_inline";
    /// `(i32 exception, ptr module, ptr name) -> void` — capture the report record
    /// (ir §6.3) and set the exception in flight.
    pub const RAISE: &str = "alm_raise";
    /// `() -> void` — write the [7.5] report for the in-flight exception.
    pub const REPORT: &str = "alm_report";
    /// `(ptr payload) -> i64` — the tap word for a reference (`abi.md` §11).
    pub const TAP: &str = "alm_tap";
    /// `(i64 tap) -> ptr` — the payload a tap names, or null having raised `StaleTap`.
    pub const DEREF: &str = "alm_deref";

    // `fixed` [7.4], laid out by `abi.md` §11.1. A decimal is variable-length, because
    // [7.4]'s intermediates are "exact however many digits they need", so every one of
    // these answers a fresh object or writes through a place.
    /// `(ptr digits, i64 scale, i64 negative) -> ptr` — a `fixed` constant from its text.
    pub const DEC_LITERAL: &str = "alm_dec_literal";
    /// `(ptr a) -> ptr` — a fresh decimal with the same value.
    pub const DEC_COPY: &str = "alm_dec_copy";
    /// `(ptr a) -> i64` — the limb count [8.4] prices by.
    pub const DEC_LIMBS: &str = "alm_dec_limbs";
    /// `(i32 op, ptr a, ptr b) -> ptr` — exact `+`, `-`, `*`.
    pub const DEC_ARITH: &str = "alm_dec_arith";
    /// `(ptr a) -> ptr` — negation.
    pub const DEC_NEG: &str = "alm_dec_neg";
    /// `(ptr a, ptr b) -> i64` — -1, 0 or 1 by value.
    pub const DEC_CMP: &str = "alm_dec_cmp";
    /// `(ptr out, ptr a, ptr b, i64 scale, i64 mode, i64 rounded) -> i32` — division.
    pub const DEC_DIV: &str = "alm_dec_div";
    /// `(ptr out, ptr a, i64 scale, i64 mode, i64 rounded) -> i32` — `rescale`.
    pub const DEC_RESCALE: &str = "alm_dec_rescale";
    /// `(ptr a, i64 precision, i64 scale) -> i32` — the range check at an assignment.
    pub const DEC_FITS: &str = "alm_dec_fits";
    /// `(ptr a) -> i64` — the scale of a stored decimal.
    pub const DEC_SCALE: &str = "alm_dec_scale";
    /// `(ptr out, ptr a) -> i32` — a scale-0 decimal as an `int` word, or `Overflow`.
    ///
    /// [7.4]: "a `fixed` is assigned to an `int` under the assignment rule above", and
    /// "Too many integer digits raises `Overflow`". The *fractional* digits are gone
    /// before this: a rescale to scale 0 is what loses them, and it is a rounding step,
    /// so `LostPrecision` is raised there and not here.
    pub const DEC_TO_INT: &str = "alm_dec_to_int";

    /// `() -> i64` — this task's own inbox word (§12.4).
    ///
    /// Only the `alm_start` wrapper calls it, to bind the initial task's queue for the
    /// `inbox` form of `start` [9.1]. A spawned task's inbox is bound by the runtime at
    /// step 4 and arrives in its word block, so nothing else needs to ask.
    pub const INBOX: &str = "alm_inbox";
    /// `(ptr code) -> i32` — the program's `start`, in one signature whatever form
    /// [9.1] gave it (`abi.md` §10). **Emitted by `almbe`, called by `almrt`**: the one
    /// symbol that goes the other way, which is why it is not in `ALL`.
    pub const START: &str = "alm_start";
    /// `() -> i32` — run every `share` initializer, in [4.2]'s order, before round 1.
    /// Emitted by `almbe` into every program, because only it knows the symbols.
    pub const SHARES: &str = "alm_shares";
    /// `(ptr init, ptr global, ptr ty) -> i32` — run one initializer under the pseudo-task's
    /// limits and seal its result into the shared region [4.2].
    pub const SHARE_INIT: &str = "alm_share_init";
    /// The options section of `abi.md` §9, likewise emitted and not called.
    pub const OPTIONS: &str = "alm_options";
    /// The declared exceptions' qualified names, in id order from the first declared id
    /// (`abi.md` §6.1). Emitted, not called: the report reads it.
    pub const EXCEPTIONS: &str = "alm_exceptions";
    /// How many names `alm_exceptions` holds, so the report can tell an id it has a name
    /// for from one it does not.
    pub const EXCEPTION_COUNT: &str = "alm_exception_count";

    /// Every symbol generated code calls, for the tests and for `almbe`'s preamble.
    pub const ALL: [&str; 25] = [
        TASK,
        INBOX,
        ENTER,
        LEAVE,
        CHARGE,
        CHARGE_QUIET,
        NEW,
        RELEASE,
        RELEASE_INLINE,
        RAISE,
        REPORT,
        SHARE_INIT,
        TAP,
        DEREF,
        DEC_LITERAL,
        DEC_COPY,
        DEC_LIMBS,
        DEC_ARITH,
        DEC_NEG,
        DEC_CMP,
        DEC_DIV,
        DEC_RESCALE,
        DEC_FITS,
        DEC_SCALE,
        DEC_TO_INT,
    ];
}

/// A heap object's prefix, `abi.md` §11: `[length][handle]` before the payload.
pub mod object {
    /// Bytes of prefix before the payload a reference points at.
    pub const PREFIX: u64 = 16;
    /// Where the element count sits, relative to the payload. Immediately before it,
    /// because [7.3]'s bounds check reads it on every index.
    pub const LENGTH: i64 = -16;
    /// Where the object's index in its task's table sits, relative to the payload.
    pub const HANDLE: i64 = -8;
    /// A tap is `(handle << 32) | generation`, so each gets half of a word.
    pub const GENERATION_BITS: u32 = 32;
    /// The handle word of an object inside a published version [8.12].
    ///
    /// Handles index a `Vec`, so no table entry can have it. Two rules are read from this
    /// one word: `alm_release` gives such an object back to nobody, and a write through a
    /// reference into one raises `ReadOnly`. -1 is a detached message copy, which step 5
    /// of the boundary gives a real handle to; -2 is never given one.
    pub const READ_ONLY_HANDLE: i64 = -2;
}

/// The `open` modes of [9.3], as the integer the compiler passes and the runtime reads.
///
/// `ModeRead`, `ModeWrite` and `ModeAppend` are not values a program can compute: [9.3]
/// writes them at the call site and `almc0` recognises them there, the way it recognises
/// a rounding mode [9.5]. So the numbering is private between the compiler and the
/// runtime, and it lives here for the reason the rest of the ABI does -- two copies would
/// disagree, and the way they would disagree is a program that opens a file for reading
/// and truncates it.
pub mod mode {
    /// `ModeRead`.
    pub const READ: i64 = 0;
    /// `ModeWrite` -- "truncate or create" [9.3].
    pub const WRITE: i64 = 1;
    /// `ModeAppend`.
    pub const APPEND: i64 = 2;

    /// The names, in the order the constants number them.
    pub const NAMES: [&str; 3] = ["ModeRead", "ModeWrite", "ModeAppend"];

    /// The integer a mode name stands for.
    pub fn of(name: &str) -> Option<i64> {
        NAMES.iter().position(|n| *n == name).map(|i| i as i64)
    }
}

/// The options section of `abi.md` §9: `@alm_options`, one `i64` per field.
///
/// [8.9]'s options are fixed when the program is compiled — "the generated program takes
/// no switch of its own" — and are part of its identity [8.4], so a build with a
/// different step budget is a different program.
pub mod options {
    /// The field names, in section order. The index in this list **is** the index in the
    /// section, so the two cannot be stated separately.
    pub const FIELDS: [&str; 15] = [
        "steps",
        "strict_steps",
        "memory",
        "tasks",
        "total_memory",
        "depth",
        "init_steps",
        "init_memory",
        "shared_memory",
        "grace",
        "grace_time",
        "socket_buffer",
        "handles",
        "seed_is_os",
        "seed",
    ];

    /// The section's values for one option set, in `FIELDS` order.
    ///
    /// `--max-digits` and `--path` are deliberately absent: neither is observable to a
    /// running program. One bounds what the compiler accepts, the other is where it
    /// looked for source.
    pub fn values(o: &crate::options::Options) -> [u64; FIELDS.len()] {
        let (is_os, seed) = match o.seed {
            crate::options::Seed::FromOs => (1, 0),
            crate::options::Seed::Fixed(n) => (0, n),
        };
        [
            o.steps,
            u64::from(o.strict_steps),
            o.memory,
            o.tasks,
            o.total_memory,
            o.depth,
            o.init_steps,
            o.init_memory,
            o.shared_memory,
            o.grace,
            o.grace_time,
            o.socket_buffer,
            o.handles,
            is_os,
            seed,
        ]
    }

    /// The field's byte offset within the section.
    pub fn offset(index: usize) -> u64 {
        index as u64 * super::WORD
    }

    /// The whole section's size.
    pub const SIZE: u64 = FIELDS.len() as u64 * super::WORD;
}

/// The mangled name of an Alúma procedure (`abi.md` §5).
///
/// No type encoding: [4.1] gives one declaration per name per module and the language has
/// no overloading, so the name is already unique. A mangling scheme would be one more
/// thing `almc0` and `almc` have to agree on byte for byte, for nothing.
pub fn mangle(module: &str, name: &str) -> String {
    format!("alm.{module}.{name}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The document is normative, so the offsets are read from it rather than restated.
    fn abi_md() -> String {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../documentation/abi.md");
        std::fs::read_to_string(&path).expect("documentation/abi.md")
    }

    /// Rows of the first markdown table under a heading containing `heading`, as
    /// `(first cell, second cell)` with the backticks stripped.
    fn table(doc: &str, heading: &str) -> Vec<(String, String)> {
        let from = doc
            .find(heading)
            .unwrap_or_else(|| panic!("no heading containing {heading:?}"));
        let mut rows = Vec::new();
        let mut started = false;
        for line in doc[from..].lines().skip(1) {
            if !line.starts_with('|') {
                if started {
                    break;
                }
                continue;
            }
            let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
            if cells.iter().all(|c| c.bytes().all(|b| b == b'-')) {
                started = true;
                continue;
            }
            if !started {
                continue; // the header row
            }
            rows.push((
                cells[0].trim_matches('`').to_owned(),
                cells.get(1).unwrap_or(&"").trim_matches('`').to_owned(),
            ));
        }
        rows
    }

    #[test]
    fn the_task_block_matches_the_document() {
        let doc = abi_md();
        let rows = table(&doc, "## 2. The task block");
        let want: Vec<(u64, &str)> = vec![
            (task::STEPS, "steps"),
            (task::FRAMES, "frames"),
            (task::LIVE, "live"),
            (task::LIMIT, "limit"),
            (task::DEPTH, "depth"),
            (task::NUMBER, "number"),
            (task::FLAGS, "flags"),
            (task::INFLIGHT, "inflight"),
        ];
        assert_eq!(rows.len(), want.len(), "fields in {rows:?}");
        for (row, (offset, name)) in rows.iter().zip(&want) {
            assert_eq!(row.0, offset.to_string(), "offset of `{name}`");
            assert_eq!(&row.1, name, "name at offset {offset}");
        }
        // `inflight` is an `i32` with four bytes of padding after it — the last field,
        // so the padding is the block's own tail — and every other field is a word.
        assert_eq!(task::SIZE, want.len() as u64 * WORD);
    }

    #[test]
    fn the_frame_header_is_three_words_and_the_slots_follow() {
        // `site` is an `i32` with four bytes of padding after it, so the slots stay
        // word-aligned: a slot holds an `i64` or a pointer and a misaligned one would
        // cost a split load on every access to every local.
        assert_eq!(frame::PREV, 0);
        assert_eq!(frame::DESC, WORD);
        assert_eq!(frame::SITE, 2 * WORD);
        assert_eq!(frame::WORDS, 3 * WORD);
    }

    #[test]
    fn every_entry_point_is_in_the_document_and_nothing_else_is() {
        let doc = abi_md();
        let rows = table(&doc, "## 7. Entry points");
        let documented: Vec<&str> = rows.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(
            documented,
            sym::ALL.to_vec(),
            "the entry points and their order"
        );
    }

    #[test]
    fn the_slot_kinds_are_the_documented_numbers() {
        // These are in generated data, so they are as fixed as an opcode.
        assert_eq!(SlotKind::Plain as u32, 0);
        assert_eq!(SlotKind::Owns as u32, 1);
        assert_eq!(SlotKind::Borrows as u32, 2);
        assert_eq!(SlotKind::Aggregate as u32, 3);
        assert_eq!(SlotKind::ViewWord as u32, 4);

        let doc = abi_md();
        let rows = table(&doc, "## 4. Procedure descriptors");
        let kinds: Vec<&str> = rows.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(kinds, vec!["0", "1", "2", "3", "4"], "the documented kinds");
    }

    #[test]
    fn an_owning_slot_and_a_borrow_never_collapse() {
        // The distinction this ABI most needs to keep: releasing a borrow frees the
        // caller's object while the caller still holds it. The IR's verifier holds a
        // parameter to never owning; this is the other end of the same rule.
        assert_eq!(SlotKind::of(true, false, false), SlotKind::Owns);
        assert_eq!(SlotKind::of(false, true, false), SlotKind::Borrows);
        assert_ne!(SlotKind::Owns, SlotKind::Borrows);
        // An owning aggregate is walked by its type, not by the slot table.
        assert_eq!(SlotKind::of(true, false, true), SlotKind::Aggregate);
        // A plain slot holds nothing to release.
        assert_eq!(SlotKind::of(false, false, false), SlotKind::Plain);
    }

    /// §6.1: predefined first, in [7.5]'s order, then the declared ones in module and
    /// declaration order.
    ///
    /// The number is in the generated code on both sides — `alm_raise` takes it, every
    /// handler dispatch compares against it — so a disagreement between two compilers
    /// would pass the fixpoint comparison and still run the wrong handler.
    #[test]
    fn exception_ids_are_the_predefined_table_then_the_declared_ones_in_order() {
        use crate::ir::{Constants, Module, Program, Types};

        let module = |name: &str, exceptions: &[&str]| Module {
            name: name.to_owned(),
            shares: Vec::new(),
            procedures: Vec::new(),
            exceptions: exceptions.iter().map(|e| (*e).to_owned()).collect(),
        };
        let program = Program {
            types: Types::default(),
            constants: Constants::default(),
            modules: vec![
                module("First", &["Empty", "Full"]),
                module("Second", &["Empty"]),
            ],
            main: "First".to_owned(),
            options: crate::options::Options::default(),
        };

        let predefined = crate::Predefined::ALL.len() as u32;
        // A predefined one keeps its position in [7.5]'s table, whether the program
        // spells it bare or qualified with `std`.
        assert_eq!(exception_id(&program, "", "Overflow"), Some(0));
        assert_eq!(
            exception_id(&program, "std", "DivideByZero"),
            Some(crate::Predefined::DivideByZero.index() as u32)
        );
        // Declared ones follow, module order then declaration order. The same *name* in
        // two modules is two exceptions [4.1], so they must not share an id.
        assert_eq!(exception_id(&program, "First", "Empty"), Some(predefined));
        assert_eq!(
            exception_id(&program, "First", "Full"),
            Some(predefined + 1)
        );
        assert_eq!(
            exception_id(&program, "Second", "Empty"),
            Some(predefined + 2)
        );
        assert_eq!(exception_count(&program), predefined + 3);
        // A module's own name does not make a predefined one its own.
        assert_eq!(exception_id(&program, "First", "Overflow"), None);
        assert_eq!(exception_id(&program, "First", "Nothing"), None);
    }

    /// §9: the section's fields are the document's, in its order.
    #[test]
    fn the_options_section_matches_the_document() {
        let doc = abi_md();
        let rows = table(&doc, "## 9. The options section");
        let listed: Vec<&str> = rows.iter().map(|(_, field)| field.as_str()).collect();
        assert_eq!(listed, options::FIELDS, "fields in {rows:?}");
        for (i, row) in rows.iter().enumerate() {
            assert_eq!(row.0, i.to_string(), "index of `{}`", row.1);
        }
        assert_eq!(
            options::values(&crate::options::Options::default()).len(),
            rows.len()
        );
        assert_eq!(options::offset(rows.len() - 1) + WORD, options::SIZE);
    }

    /// The two symbols that go the other way are not in `ALL`, which is what generated
    /// code *calls*: `almbe` emits these and `almrt` reads them (`abi.md` §9, §10).
    #[test]
    fn the_symbols_almbe_emits_are_not_among_the_ones_it_calls() {
        assert!(!sym::ALL.contains(&sym::START));
        assert!(!sym::ALL.contains(&sym::OPTIONS));
    }

    #[test]
    fn a_mangled_name_is_the_qualified_name_and_nothing_more() {
        assert_eq!(mangle("Main", "start"), "alm.Main.start");
        // A generic instance is already a module of its own [4.4], so it needs no
        // further decoration either.
        assert_eq!(mangle("Good", "size"), "alm.Good.size");
    }

    #[test]
    fn a_status_is_two_values() {
        assert_eq!(status::OK, 0);
        assert_eq!(status::RAISED, 1);
        let doc = abi_md();
        let rows = table(&doc, "## 6. Status, and exceptions by branch");
        assert_eq!(
            rows.iter().map(|(v, _)| v.as_str()).collect::<Vec<_>>(),
            vec!["0", "1"],
            "the documented statuses"
        );
    }
}
