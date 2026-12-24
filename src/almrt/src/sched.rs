//! The round boundary [8.3]: the gate every task parks at, and the ten steps.
//!
//! ADR-009 makes a task an OS thread and the boundary the only synchronisation, because
//! [8.7.1] guarantees "no memory that can change is reachable from two tasks" and so
//! program data needs no locks. This module is that boundary, and ADR-009's constraint —
//! "design `almrt`'s task representation so that the swap [to green threads] is contained
//! in one module" — is why the gate is a structure with a contract rather than a `Barrier`
//! spread through the runtime.
//!
//! **Why not `std::sync::Barrier`.** It is built for a fixed party size, and the number of
//! threads at this boundary changes every round: [8.3] step 3 records tasks that ended and
//! step 4 numbers tasks created in the round. A barrier whose count is wrong either
//! deadlocks, when it waits for a task that has ended, or releases early, when it does not
//! wait for one that was created. The gate below counts the live tasks each round instead.
//!
//! **What parks here.** Every live task's thread, each round, whether it ran or was
//! blocked. [8.3]: "When every task has stopped, the round ends" — and a blocked task has
//! stopped. A blocked task's thread arrives at once and leaves again without running,
//! which is what "A blocked task is not run and consumes no work" means in the only sense
//! a thread can honour it: no steps are charged and no program code runs.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};

use alm_core::abi;

/// [8.3]: "Execution proceeds in numbered rounds, **starting at 1**." Named so that the
/// number is pinned by a test rather than by a literal nobody reads.
pub(crate) const FIRST_ROUND: i64 = 1;

/// Why a task is parked at the gate.
///
/// [8.3] distinguishes three states — "At any time a task is runnable, blocked, or ended"
/// — and the reason a *runnable* task stopped matters too, because [8.6]'s `Deadlock`
/// turns on it: "A task that has merely yielded or used up its budget is runnable, so it
/// prevents this."
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum Parked {
    /// Stopped for the rest of the round but runnable in the next: `sync()`, or a spent
    /// budget. [8.3]: "It stays runnable and resumes in the next round."
    #[default]
    Yielded,
    /// Idle repaying a budget debt [8.4]. Runnable, but it will not run until the
    /// refreshes bring the balance above zero. Told apart from `Yielded` because [8.11]'s
    /// grace counter "advances at each boundary at which the task is closing and ran in
    /// the round. A task that is idle repaying a budget debt is not counted."
    Repaying,
    /// Blocked on an outside event [8.3]: a read, `open`, a write waiting for buffer
    /// space. Prevents `Deadlock` [8.6], because the event is pending.
    Outside,
    // An `Ended` reason belongs here too, but the ending slice is what gives it a meaning:
    // a thread that leaves changes the party, and nothing yet changes the party. A variant
    // no code can construct is a promise, not a fact, so it is added with the step 3 that
    // records it.
}

/// What one round's boundary did, in the order it did it.
///
/// Recorded so the order can be asserted. [8.3] numbers the ten steps and several of them
/// are ordered against each other for stated reasons — step 9 comes after step 7 "so that
/// a read that completes at the same boundary as its cancel is dropped" — so the order is
/// normative and a test has to be able to see it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Step {
    /// 1. Buffered output is written in task-number order.
    Output,
    /// 2. Closing tasks whose grace counter has reached `--grace` are stopped.
    Grace,
    /// 3. Tasks that ended are recorded; their queues are discarded and their views end.
    Ended,
    /// 4. Tasks created in this round are numbered and placed in the tree.
    Numbered,
    /// 5. Messages and answers are appended to their receivers' queues.
    Messages,
    /// 6. Published versions become visible; the growth of steps 3, 5 and 6 is checked.
    Versions,
    /// 7. Cancels and signals are applied; the marked set is closed.
    Cancels,
    /// 8. The failures of tasks that ended are handled.
    Failures,
    /// 9. Outside events take effect.
    Outside,
    /// 10. The next round begins.
    Next,
}

impl Step {
    /// Every step, in [8.3]'s order. The boundary walks this and nothing else, so a step
    /// cannot be added out of order or left out.
    pub(crate) const ALL: [Step; 10] = [
        Step::Output,
        Step::Grace,
        Step::Ended,
        Step::Numbered,
        Step::Messages,
        Step::Versions,
        Step::Cancels,
        Step::Failures,
        Step::Outside,
        Step::Next,
    ];
}

/// The gate, and the round it is counting.
struct Gate {
    /// The round now running. Written only here, at step 10.
    round: i64,
    /// How many threads must arrive before the round can end: the live tasks.
    expected: usize,
    /// How many have arrived in this round.
    arrived: usize,
    /// The steps of the last boundary, for the order assertion.
    trace: Vec<Step>,
}

/// The boundary of [8.3]. One per program.
pub(crate) struct Boundary {
    gate: Mutex<Gate>,
    /// Woken when the round advances.
    next_round: Condvar,
}

impl Boundary {
    const fn new() -> Self {
        Self {
            gate: Mutex::new(Gate {
                round: FIRST_ROUND,
                expected: 1,
                arrived: 0,
                trace: Vec::new(),
            }),
            next_round: Condvar::new(),
        }
    }
}

pub(crate) static BOUNDARY: Boundary = Boundary::new();

/// The round now running. Starts at 1 and only ever increases.
///
/// Read only by tests until the grace counter [8.11] needs it: "the counter advances at
/// each boundary at which the task is closing and ran in the round."
#[allow(dead_code)]
pub(crate) fn round() -> i64 {
    BOUNDARY
        .gate
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .round
}

/// Set while the ten steps are running, so a debug build can tell "a task reaching its own
/// state" from "the boundary reaching everyone's" (ADR-017, rule 2).
///
/// An atomic and not a field of the gate, because the steps run with the gate locked and
/// `crossing()` is read from inside them: a step that refreshes budgets asks the registry
/// for every task, and the registry asserts it is being read at a boundary. A field would
/// make that assertion re-lock a `Mutex` the same thread already holds, which is a
/// deadlock, and a deadlock that only a debug build reaches is worse than no assertion.
static CROSSING: AtomicBool = AtomicBool::new(false);

/// Is the ten-step phase running?
pub(crate) fn crossing() -> bool {
    CROSSING.load(Ordering::Relaxed)
}

/// How many tasks the gate waits for. Changed at step 4 and step 3, while everything is
/// parked.
///
/// Nothing changes the party yet: a program has one task until `spawn` exists, and that
/// slice is this function's first caller outside a test.
#[allow(dead_code)]
pub(crate) fn set_expected(live: usize) {
    let mut gate = BOUNDARY.gate.lock().unwrap_or_else(|e| e.into_inner());
    gate.expected = live;
}

/// Park at the boundary and return the round that then begins [8.3].
///
/// The caller has stopped for this round, for the reason it gives. The last thread to
/// arrive runs the ten steps and advances the round; the rest wait for it. Which thread
/// that is depends on timing and nothing may observe it, which is why the steps touch only
/// state the boundary owns.
pub(crate) fn park(why: Parked) -> i64 {
    let mut gate = BOUNDARY.gate.lock().unwrap_or_else(|e| e.into_inner());
    let arrived_in = gate.round;
    gate.arrived += 1;
    if gate.arrived >= gate.expected {
        // The last to arrive: every task has stopped, so the round ends [8.3].
        CROSSING.store(true, Ordering::Relaxed);
        gate.trace.clear();
        for step in Step::ALL {
            gate.trace.push(step);
            // The lock is held throughout: the ten steps are a single-threaded phase and
            // every other task is parked below, which is ADR-017's rule 2 in code. A step
            // that needs to block on the outside world does it here, where no task is
            // running, which is also where [8.3] puts it.
            cross(step, &mut gate);
        }
        gate.arrived = 0;
        CROSSING.store(false, Ordering::Relaxed);
        let now = gate.round;
        drop(gate);
        // Notified after the lock is dropped so the woken threads do not immediately
        // block on it again.
        BOUNDARY.next_round.notify_all();
        return now;
    }
    let _ = why;
    while gate.round == arrived_in {
        gate = BOUNDARY
            .next_round
            .wait(gate)
            .unwrap_or_else(|e| e.into_inner());
    }
    gate.round
}

/// One of [8.3]'s ten steps.
///
/// Every step is named here even where it has nothing to do yet, and the ones that do not
/// say which phase item fills them. A step that simply did not exist could be added later
/// in the wrong place; a step that is already in the list can only be filled in.
fn cross(step: Step, gate: &mut Gate) {
    match step {
        // 1. "Buffered output is written in task-number order, and socket output is
        //    offered to the operating system."
        Step::Output => crate::file::flush_at_boundary(),
        // 2. [8.11]'s backstop. Phase 6, the ending slice.
        Step::Grace => {}
        // 3. Tasks that ended. Phase 6, the ending slice.
        Step::Ended => {}
        // 4. `spawn`'s new tasks are numbered [8.1]. Phase 6, the spawn slice.
        Step::Numbered => {}
        // 5. Messages are appended to their receivers' queues [8.2]. Phase 6, messages.
        Step::Messages => {}
        // 6. Published versions become visible [8.12]. Phase 6, views.
        Step::Versions => {}
        // 7. Cancels and signals [8.11]. Phase 6, the ending slice.
        Step::Cancels => {}
        // 8. The failures of tasks that ended [8.6]. Phase 6, the failure slice.
        Step::Failures => {}
        // 9. "Outside events take effect: input, accepts, connects, expiries of timers and
        //    timeouts, and completions of writes." Reads block in place for now, which is
        //    the same round they would complete in with one task; the replay log [8.7] is
        //    Phase 7's and is what makes the distinction observable.
        Step::Outside => {}
        // 10. "The next round begins", which is where [8.4] refreshes every live task's
        //     budget: "At the start of every round each live task's budget is increased by
        //     `N`, capped at `N`".
        Step::Next => {
            gate.round += 1;
            refresh_budgets();
        }
    }
}

/// [8.4]'s refresh: add `N` to every live task's balance and cap it at `N`.
///
/// **Add**, not assign. [8.4] works the arithmetic through: "with a full budget `N`, an
/// operation costing 2.5 `N` leaves -1.5 `N`; the next round's refresh gives -0.5 `N` and
/// the task stays idle; the round after that it runs with 0.5 `N`." Assigning `N` outright
/// would forgive a debt the section says "is kept without a bound", and a task could
/// overspend without ever paying for it.
///
/// The cap is what "stops a long-blocked task from banking budget".
fn refresh_budgets() {
    // `--steps` is at least 1 [8.9], but a runtime that trusts what an option says is one
    // that misbehaves if the option ever changes, so the floor is taken here.
    let n = crate::option("steps").max(1);
    // Sound by ADR-017 rule 2: every task is parked, and this runs inside the ten steps.
    for state in crate::registry_at_boundary() {
        let block = state.block_at_boundary();
        if block.flags & abi::task::FLAG_STRICT_STEPS as i64 != 0 {
            // "The balance is also set to `N` at the start of every round, so no debt is
            // carried and a task never idles for it" [8.4]. Under `--strict-steps` the
            // budget is a limit and not a time slice, so there is nothing to repay.
            block.steps = n;
        } else {
            block.steps = block.steps.saturating_add(n).min(n);
        }
    }
}

// -- The entry point (abi §12) ---------------------------------------------------

/// `sync()` -- [8.3]: "stops the caller for the rest of the round. It stays runnable and
/// resumes in the next round."
///
/// Not `park_as(Yielded)` but `crate::park()`, which is the repay loop: a task that calls
/// `sync` with a negative balance has a debt to pay, and [8.4] says it "stays idle until
/// the refreshes bring the balance back above zero". Returning after one boundary with
/// nothing to spend would have the next charge park again anyway, a round later than the
/// spec puts it.
///
/// [8.3] also makes `sync` an interruption point, where a closing task has `Closed` raised
/// [8.11]. Nothing can be closing yet -- there is no `cancel` and no second task -- so the
/// check is the ending slice's, and this returns `OK` until then rather than pretending to
/// have made it.
#[unsafe(export_name = "alm.std.sync")]
pub unsafe extern "C" fn sync() -> i32 {
    crate::park();
    abi::status::OK
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ten steps run in [8.3]'s order, all of them, once each.
    ///
    /// The order is normative and the section says why for at least one pair: step 9 comes
    /// after step 7 "so that a read that completes at the same boundary as its cancel is
    /// dropped". Most of the steps are empty in this slice, so this is the only thing that
    /// can hold them in place until they are filled.
    #[test]
    fn the_boundary_runs_the_ten_steps_in_order() {
        let _held = crate::tests::alone();
        set_expected(1);
        park(Parked::Yielded);
        let gate = BOUNDARY.gate.lock().unwrap_or_else(|e| e.into_inner());
        // Spelled out here rather than compared against `Step::ALL`, which is what the
        // boundary walks: a test that reads its expectation from the thing it is testing
        // passes however that thing is reordered. These ten are [8.3]'s own numbering,
        // transcribed by hand.
        let numbered = [
            Step::Output,   // 1. buffered output, in task-number order
            Step::Grace,    // 2. grace counters
            Step::Ended,    // 3. tasks that ended; queues discarded, views ended
            Step::Numbered, // 4. tasks created in the round are numbered
            Step::Messages, // 5. messages and answers appended
            Step::Versions, // 6. published versions become visible
            Step::Cancels,  // 7. cancels and signals; the marked set is closed
            Step::Failures, // 8. failures of tasks that ended
            Step::Outside,  // 9. outside events take effect -- after 7, so that a read
            //    completing at the same boundary as its cancel is dropped
            Step::Next, // 10. the next round begins
        ];
        assert_eq!(gate.trace.len(), 10, "ten steps, no more and no fewer");
        assert_eq!(
            gate.trace.as_slice(),
            numbered.as_slice(),
            "and in the order [8.3] numbers them"
        );
    }

    /// Every live thread parks, the last one crosses, and all of them leave together
    /// [8.3]: "Within a round, tasks may run in any order or at the same time".
    ///
    /// Run many times with a different number of threads, because which thread crosses
    /// depends on timing: a gate that only works when the threads arrive in a particular
    /// order would pass with one attempt.
    #[test]
    fn every_thread_leaves_the_gate_in_the_same_round() {
        let _held = crate::tests::alone();
        for party in 2..=8 {
            let before = round();
            set_expected(party);
            let rounds: Vec<i64> = std::thread::scope(|s| {
                let handles: Vec<_> = (0..party)
                    .map(|_| s.spawn(|| park(Parked::Yielded)))
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().expect("joined"))
                    .collect()
            });
            assert!(
                rounds.iter().all(|r| *r == before + 1),
                "with {party} threads the round advanced once for all of them, not {rounds:?}"
            );
        }
        set_expected(1);
    }

    /// The gate waits for the party it is told about, and not for the one it had.
    ///
    /// This is why `std::sync::Barrier` is not the structure: [8.3] step 3 records tasks
    /// that ended and step 4 numbers tasks created in the round, so the party changes
    /// between rounds. A fixed count waits for a task that has ended — a deadlock — or
    /// releases without one that was created.
    #[test]
    fn the_party_can_change_between_rounds() {
        let _held = crate::tests::alone();
        for party in [3usize, 1, 5, 2] {
            let before = round();
            set_expected(party);
            std::thread::scope(|s| {
                for _ in 0..party {
                    s.spawn(|| park(Parked::Yielded));
                }
            });
            assert_eq!(round(), before + 1, "a party of {party} crossed once");
        }
        set_expected(1);
    }
}
