//! The step and size tables of [8.4].
//!
//! Both tables are shared because three different pieces have to agree about them:
//! `almc0`/`almc` decide where a charge site goes and what constant it charges
//! (ADR-005), `almbe` lowers those sites, and `almrt` charges what it cannot know
//! statically (a copy price depends on the object graph at run time).
//!
//! Charges are **per event and are never coalesced** (ADR-005): a task yields
//! exactly where its budget crosses zero, and under `--strict-steps` `OutOfSteps`
//! lands at a specific site, so folding a block's charges into one subtraction moves
//! an observable yield point.

/// One row of the step table of [8.4], as a name a charge can carry.
///
/// **Why a charge names its row.** Determinism does not rest on the step *total*; it
/// rests on where the total crosses zero, because that is where a task yields and
/// therefore which round its next `send` lands in [8.7]. A charge that is attributed to
/// the wrong event has the right total and the wrong yield point, and nothing about the
/// numbers alone can tell the two apart. Naming the row makes the attribution part of
/// the artifact, so the fixpoint comparison checks that the two compilers agree about
/// *why* each step is charged and not merely how many.
///
/// The 14th row of the table, "`int` and `byte` arithmetic, comparison, indexing |
/// free", has no variant: it is the absence of a charge, and [`Event::describe`]
/// documents the whole table including it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Event {
    /// A simple statement: assignment, call, `return`, `raise`, `defer`.
    Statement,
    /// Evaluating the condition of `if`, `elsif` or `while`, each time.
    Condition,
    /// Entering a user-defined procedure.
    ProcedureEntry,
    /// Unwinding one procedure frame. Never emitted: the unwinder counts it (ADR-006).
    FrameUnwind,
    /// A `fixed` add or subtract: the limb count of the larger operand.
    FixedAddSub,
    /// A `fixed` multiply or divide: the product of the operands' limb counts.
    FixedMulDiv,
    /// The copy price of what is created or copied: `new`, `send`, `answer`.
    CopyPrice,
    /// `spawn`: 1 + the copy price of the copied arguments.
    Spawn,
    /// `publish`: 1 + the copy price of the graph published.
    Publish,
    /// `round`, `replyTo`, `link`, `cancel`, `awaitEnd`, `disown`, `ended`, `failed`,
    /// `closing`, `newView`, `latest`, `version`, `awaitChange`.
    TaskOperation,
    /// Releasing one object, counted over the graph a place owns.
    Release,
    /// Reaching a field or element through a `tap`.
    TapReach,
    /// Converting a `tap` argument to a `ref` parameter, which checks it once [7.2].
    TapConvert,
}

impl Event {
    /// Every row of [8.4]'s step table, in the order the reference lists them, paired
    /// with the event that charges it. The free row has no event.
    ///
    /// This is what makes the table auditable rather than merely implemented: a row the
    /// reference adds and the implementation forgets shows up as a row with no event,
    /// and an event the implementation invents shows up as an event in no row.
    pub const TABLE: [(&'static str, Option<Event>); 14] = [
        (
            "a simple statement (assignment, call, `return`, `raise`, `defer`)",
            Some(Event::Statement),
        ),
        (
            "evaluating the condition of `if`, `elsif` or `while`",
            Some(Event::Condition),
        ),
        (
            "entering a user-defined procedure",
            Some(Event::ProcedureEntry),
        ),
        ("unwinding one procedure frame", Some(Event::FrameUnwind)),
        ("`fixed` add or subtract", Some(Event::FixedAddSub)),
        ("`fixed` multiply or divide", Some(Event::FixedMulDiv)),
        ("`new`, `send`, `answer`", Some(Event::CopyPrice)),
        ("`spawn`", Some(Event::Spawn)),
        ("`publish`", Some(Event::Publish)),
        (
            "`round`, `replyTo`, `link`, `cancel`, `awaitEnd`, `disown`, `ended`, \
             `failed`, `closing`, `newView`, `latest`, `version`, `awaitChange`",
            Some(Event::TaskOperation),
        ),
        ("releasing one object", Some(Event::Release)),
        (
            "reaching a field or element through a `tap`",
            Some(Event::TapReach),
        ),
        (
            "converting a `tap` argument to a `ref` parameter, which checks it once (7.2)",
            Some(Event::TapConvert),
        ),
        ("`int` and `byte` arithmetic, comparison, indexing", None),
    ];

    /// How [8.4] prices this row.
    pub const fn pricing(self) -> Pricing {
        match self {
            // Every flat row of the table costs exactly 1. Worth stating rather than
            // hiding: an emitted charge of anything else for one of these means a cost
            // was computed where it should have been looked up.
            Event::Statement
            | Event::Condition
            | Event::ProcedureEntry
            | Event::FrameUnwind
            | Event::TaskOperation
            | Event::TapReach
            | Event::TapConvert => Pricing::Flat(1),

            // Genuinely unknown until it runs. A `fixed` intermediate has no declared
            // precision [7.4], so its limb count is a property of the value; a release
            // walks what a place owns, and an array's length and a `nil` field are not
            // in the text [7.6].
            Event::FixedAddSub | Event::FixedMulDiv | Event::Release => Pricing::Runtime,

            // A copy price is a function of the *graph*, which is sometimes fixed by the
            // text and sometimes not: `new(R)` creates one object of known size, and a
            // string literal a known length, while `new(array of T, n)`, `send` and
            // `publish` copy a shape the run decides. Both forms are allowed, and which
            // one a site uses must be a function of the IR alone so that the two
            // compilers fold the same sites — `copy_price` of a statically known graph is
            // such a function.
            Event::CopyPrice | Event::Spawn | Event::Publish => Pricing::EitherWay,
        }
    }

    /// The cost of this event when the table fixes it, for a charge that looks it up.
    pub const fn constant_steps(self) -> Option<u64> {
        match self.pricing() {
            Pricing::Flat(n) => Some(n),
            Pricing::Runtime | Pricing::EitherWay => None,
        }
    }

    /// The row of [8.4] this event charges, for a diagnostic.
    pub fn describe(self) -> &'static str {
        Self::TABLE
            .iter()
            .find_map(|(text, e)| (*e == Some(self)).then_some(*text))
            .expect("every event is a row of the table")
    }
}

/// How a row of [8.4] arrives at its cost.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pricing {
    /// The table gives a number. Always 1, for every such row.
    Flat(u64),
    /// Only the run knows: a limb count, or the shape of a graph being released.
    Runtime,
    /// A copy price, which the program text fixes at some sites and not at others.
    EitherWay,
}

/// Steps charged for the fixed-cost events of the step table.
///
/// The library procedures [8.4] prices at one step each.
///
/// Transcribed from the table's own row, in its order. `self` is **not** here and is not
/// anywhere else either: it renames a value the task already holds, and [8.4] gives it no
/// row, so it costs nothing beyond the statement it stands in.
pub const TASK_OPERATIONS: [&str; 13] = [
    "round",
    "replyTo",
    "link",
    "cancel",
    "awaitEnd",
    "disown",
    "ended",
    "failed",
    "closing",
    "newView",
    "latest",
    "version",
    "awaitChange",
];

/// `int` arithmetic, comparison and indexing are free, and so are expressions in
/// general: their size is fixed by the program text, and everything that loops is
/// charged through a condition or a call.
pub mod cost {
    /// A simple statement: assignment, call, `return`, `raise`, `defer`.
    pub const SIMPLE_STATEMENT: u64 = 1;
    /// Evaluating the condition of `if`, `elsif` or `while`, each time.
    pub const CONDITION: u64 = 1;
    /// Entering a user-defined procedure.
    pub const PROCEDURE_ENTRY: u64 = 1;
    /// Unwinding one procedure frame. Counted by our own unwinder (ADR-006).
    pub const FRAME_UNWIND: u64 = 1;
    /// `round`, `replyTo`, `link`, `cancel`, `awaitEnd`, `disown`, `ended`, `failed`,
    /// `closing`, `newView`, `latest`, `version`, `awaitChange`.
    pub const TASK_OPERATION: u64 = 1;
    /// The fixed part of `spawn` (1 + the copy price of the arguments).
    pub const SPAWN_BASE: u64 = 1;
    /// The fixed part of `publish` (1 + the copy price of the graph).
    pub const PUBLISH_BASE: u64 = 1;
}

/// Size units for a `fixed(p, s)`: one unit per 18 digits, `⌈p / 18⌉`.
///
/// 18 is not a free choice: it is why ADR-007 stores decimals in base 10^18 limbs.
/// A unit *is* a limb, so the published add/subtract and multiply costs below are
/// only correct for that radix.
pub const DIGITS_PER_LIMB: u32 = 18;

/// Limb count of a `fixed(p, s)` value, which is also its size in units.
pub const fn fixed_limbs(precision: u32) -> u64 {
    // `p` is at least 1 for any declarable type, but be defensive: a zero-digit
    // number still occupies one limb.
    if precision == 0 {
        1
    } else {
        precision.div_ceil(DIGITS_PER_LIMB) as u64
    }
}

/// Steps for a `fixed` add or subtract: the limb count of the larger operand.
pub const fn fixed_add_cost(left_limbs: u64, right_limbs: u64) -> u64 {
    if left_limbs > right_limbs {
        left_limbs
    } else {
        right_limbs
    }
}

/// Steps for a `fixed` multiply or divide: the product of the operands' limb counts.
pub const fn fixed_mul_cost(left_limbs: u64, right_limbs: u64) -> u64 {
    left_limbs.saturating_mul(right_limbs)
}

/// Units charged per 16 units of copied payload, per the copy-price rule.
pub const UNITS_PER_COPY_STEP: u64 = 16;

/// The copy price of a set of objects: one step per object, plus one step per 16
/// units, rounded up.
///
/// Charged by `new`, `send` and `answer`, and as the variable part of `spawn` and
/// `publish`. A reference into the shared region or into a version counts as one
/// unit and is not followed, so `units` must already have been computed under that
/// rule — see [8.4] and [8.12].
pub const fn copy_price(objects: u64, units: u64) -> u64 {
    objects.saturating_add(units.div_ceil(UNITS_PER_COPY_STEP))
}

/// Size in units of the one-unit values: `int`, `bool`, `char`, any reference,
/// `mailbox`, `reply`, `publisher`, `task`, `File`, `Listener`, and a `view` whose
/// owner is still live.
pub const SCALAR_UNITS: u64 = 1;

/// Units of a record: 1 for the record itself plus the sum of its fields.
pub fn record_units(field_units: impl IntoIterator<Item = u64>) -> u64 {
    1 + field_units.into_iter().sum::<u64>()
}

/// Units of `n` elements of a type that is **not** `byte`: `n × size(T)`.
///
/// Call [`crate::ir::Types::elements_units`] instead wherever the element type is in
/// hand. `byte` is the one row of the size table where an array is not its element's
/// size times its length — "an array of `n` bytes is ⌈n / 8⌉" [8.4] — and this function
/// cannot see the element type, so it cannot apply that row. It is kept because the
/// arithmetic is the same for every other element type and `Types` delegates to it.
pub const fn array_units(n: u64, element_units: u64) -> u64 {
    n.saturating_mul(element_units)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The step table in the code and the step table in [8.4] are the same table.
    ///
    /// Read out of the reference rather than restated here, because a copy is what drifts
    /// — and this table is the whole of the determinism guarantee. A row the reference
    /// gains and `Event` does not, or the reverse, fails here rather than in Phase 6 as a
    /// task yielding in the wrong round.
    #[test]
    fn the_event_table_is_the_table_of_section_eight_four() {
        let reference = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../documentation/language_reference.md"),
        )
        .expect("the reference is beside the code");

        // The step table is the first table after the "**Steps.**" paragraph of [8.4].
        let after = reference
            .split_once("**Steps.** A task's execution is counted in abstract steps:")
            .expect("[8.4] still introduces the step table in those words")
            .1;
        let rows: Vec<(String, String)> = after
            .lines()
            .skip_while(|l| !l.starts_with("| Event"))
            .skip(2)
            .take_while(|l| l.starts_with('|'))
            .map(|l| {
                let cells: Vec<&str> = l.trim_matches('|').split('|').map(str::trim).collect();
                (cells[0].to_owned(), cells[1].to_owned())
            })
            .collect();

        assert_eq!(
            rows.len(),
            Event::TABLE.len(),
            "[8.4] has {} rows and `Event::TABLE` has {}:\n{rows:#?}",
            rows.len(),
            Event::TABLE.len()
        );

        for (i, ((event, steps), (described, _))) in rows.iter().zip(Event::TABLE).enumerate() {
            // The reference's wording is the authority; `describe` must quote it.
            let described: String = described.split_whitespace().collect::<Vec<_>>().join(" ");
            assert_eq!(
                event, &described,
                "row {i} of [8.4] is {event:?}, and the code calls it {described:?}"
            );
            // And the cost cell has to agree about whether the row is a constant.
            let constant = Event::TABLE[i].1.and_then(Event::constant_steps);
            match (steps.as_str(), constant) {
                ("1", Some(1)) | ("1 each time", Some(1)) | ("1 each", Some(1)) => {}
                ("free", None) => assert!(Event::TABLE[i].1.is_none(), "the free row has no event"),
                (_, None) => assert!(
                    Event::TABLE[i].1.is_some(),
                    "row {i} is priced at run time, so it needs an event"
                ),
                (cell, c) => panic!("row {i} costs {cell:?} in [8.4] but {c:?} in the code"),
            }
        }
    }

    #[test]
    fn every_event_is_a_row_and_every_row_but_one_is_an_event() {
        // The free row is the only one with no event: a charge nobody emits.
        let without = Event::TABLE.iter().filter(|(_, e)| e.is_none()).count();
        assert_eq!(without, 1, "only `int` arithmetic is free");
        // And no event appears twice, which would make `describe` pick the wrong row.
        let mut seen: Vec<Event> = Event::TABLE.iter().filter_map(|(_, e)| *e).collect();
        let before = seen.len();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), before, "an event names two rows");
        assert_eq!(before, 13, "13 charged rows");
    }

    #[test]
    fn limbs_are_eighteen_digits_each() {
        assert_eq!(fixed_limbs(1), 1);
        assert_eq!(fixed_limbs(18), 1);
        assert_eq!(fixed_limbs(19), 2);
        assert_eq!(fixed_limbs(36), 2);
        assert_eq!(fixed_limbs(37), 3);
    }

    #[test]
    fn add_takes_the_larger_and_multiply_the_product() {
        assert_eq!(fixed_add_cost(fixed_limbs(20), fixed_limbs(5)), 2);
        assert_eq!(fixed_add_cost(fixed_limbs(5), fixed_limbs(20)), 2);
        assert_eq!(fixed_mul_cost(fixed_limbs(20), fixed_limbs(40)), 2 * 3);
    }

    #[test]
    fn copy_price_rounds_the_unit_part_up() {
        // One object of 1 unit: 1 + ⌈1/16⌉ = 2.
        assert_eq!(copy_price(1, 1), 2);
        assert_eq!(copy_price(1, 16), 2);
        assert_eq!(copy_price(1, 17), 3);
        // Nothing copied costs nothing.
        assert_eq!(copy_price(0, 0), 0);
    }

    #[test]
    fn the_unit_part_is_rounded_over_the_total_not_per_object() {
        // [8.4]: "one step for each object plus one step for each 16 units, rounded
        // up". The rounding applies once, to the total — two 1-unit objects cost
        // 2 + ⌈2/16⌉ = 3, not 2 + 1 + 1 = 4. This test exists to pin that reading,
        // because both are grammatical readings of the sentence and they differ.
        assert_eq!(copy_price(2, 2), 3);
        assert_eq!(copy_price(3, 33), 6);
        // A graph of many small objects is charged mostly per object.
        assert_eq!(copy_price(100, 100), 100 + 7);
    }

    #[test]
    fn a_zero_digit_precision_still_occupies_one_limb() {
        // Not reachable from a declarable type — `fixed(0, s)` is not one — but the
        // branch exists, so it is pinned rather than left to a future refactor.
        assert_eq!(fixed_limbs(0), 1);
    }

    #[test]
    fn the_sizes_the_spec_works_out_by_hand() {
        // "a tree node with a key and two children is 4 units" [8.4].
        assert_eq!(record_units([SCALAR_UNITS, SCALAR_UNITS, SCALAR_UNITS]), 4);
        // "a 1000-character string is 1001" — a string is a `ref array of char` [3.4].
        // The header is the `ref array`'s own; `ir::Types::ref_array_object_units` adds
        // it, and pins this case against the element type, which is what the `byte` row
        // of the table needs.
        assert_eq!(1 + array_units(1000, SCALAR_UNITS), 1001);
        // A fixed-length array has no header of its own.
        assert_eq!(array_units(1000, SCALAR_UNITS), 1000);
    }

    #[test]
    fn a_wide_decimal_array_does_not_overflow_the_counter() {
        // Saturating, not wrapping: an absurd size must report OutOfMemory, not wrap
        // to a small live size and be allowed.
        assert_eq!(array_units(u64::MAX, 2), u64::MAX);
        assert_eq!(fixed_mul_cost(u64::MAX, 2), u64::MAX);
    }
}
