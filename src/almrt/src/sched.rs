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

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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
    /// Blocked in `await` [8.2]: waiting for a message.
    ///
    /// One of the two reasons `Deadlock` is about. [8.6] is explicit that the others are
    /// not: "A task that has merely yielded or used up its budget is runnable, so it prevents
    /// this", and a task waiting for the outside world is waiting for an event that is
    /// pending.
    Blocked,
    /// Blocked in `awaitEnd(h)` [8.10]: waiting for the task in this slot.
    ///
    /// *Which* task, because [8.3] step 10 makes "a child it waits for has ended" one of the
    /// conditions that wake a blocked task. Without the slot, a parent whose child ended at
    /// this very boundary still looks blocked, and every two-task program in the corpus
    /// deadlocked one round before it finished.
    AwaitingEnd(usize),
    /// Blocked in `awaitChange(v, seen)` [8.12]: waiting for a version above `seen` of the
    /// view this word names.
    ///
    /// Both, for the reason `AwaitingEnd` carries a slot: a version published in the round
    /// that is ending becomes visible at step 6 of this very boundary, so a reader parked
    /// here is about to wake and `Deadlock` must not count it as blocked for good.
    AwaitingChange(i64, i64),
    /// Blocked in `sleep(ms)` [9.6]: waiting for the clock to reach this reading.
    ///
    /// The deadline and not the remaining time, because `now()` is sampled once a round:
    /// a task that asked to wake at a time wakes at the first round whose sample is at or
    /// past it, however many rounds that takes.
    Sleeping(i64),
    /// Blocked in `sleepRounds(n)` [9.6]: waiting for this round to begin.
    ///
    /// Told apart from `Sleeping` because "A task in `sleepRounds` does not wait for time:
    /// when every task is blocked or sleeping by rounds, the rounds go on at once" -- so a
    /// task parked here is a reason *not* to wait for the clock, and one parked in
    /// `Sleeping` is the only reason to.
    SleepingRounds(i64),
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
    /// The highest task number handed out. [8.1]: "A task's number is therefore always
    /// greater than its parent's" -- which holds because numbers only ever increase and a
    /// parent was numbered in an earlier round than its child, or is the initial task.
    highest_number: i64,
    /// Tasks numbered at this boundary whose threads have not been started yet.
    ///
    /// Started *after* the gate is released, not inside the steps: a thread started while
    /// the ten steps are running would be a task running during the single-threaded phase,
    /// which is ADR-017 rule 2 broken. The list is drained by whoever crossed, as its last
    /// act before returning to its own program.
    starting: Vec<Starting>,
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
                highest_number: 1,
                starting: Vec::new(),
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
    // Before the lock: which thread arrives last is what decides which runs the ten steps,
    // and [8.3] lets that be any of them. Perturbed here so the property test sees a
    // different one each run.
    crate::jitter::perturb();
    let mut gate = BOUNDARY.gate.lock().unwrap_or_else(|e| e.into_inner());
    // Under the lock, so that the thread running the steps reads it in order: step 2 asks
    // every closing task whether it ran in the round that is ending [8.11].
    crate::note_park_reason(why);
    let waiting_since = std::time::Instant::now();
    let arrived_in = gate.round;
    gate.arrived += 1;
    if gate.arrived >= gate.expected {
        // The last to arrive: every task has stopped, so the round ends [8.3].
        let starting = run_the_steps(&mut gate);
        let now = gate.round;
        drop(gate);
        // Notified after the lock is dropped so the woken threads do not immediately
        // block on it again.
        BOUNDARY.next_round.notify_all();
        // And started after that, for a stronger reason: a thread started while the lock
        // was held would be a task running during the single-threaded phase, which is
        // ADR-017 rule 2 broken. Starting them here is also what [8.1] asks for -- "The
        // new task starts in the round after the one in which it was spawned" -- because
        // the round this returns is that next one.
        start_threads(starting);
        // Checked here too: the thread that crossed may have stopped *itself* at step 2.
        return stop_here_if_stopped(now, waiting_since);
    }
    while gate.round == arrived_in {
        gate = BOUNDARY
            .next_round
            .wait(gate)
            .unwrap_or_else(|e| e.into_inner());
    }
    let now = gate.round;
    drop(gate);
    stop_here_if_stopped(now, waiting_since)
}

/// What a thread does when it wakes: charge its grace budget, and never return if the
/// backstop stopped it [8.11].
///
/// Stopping cannot be a raise. An exception runs the frame's deferred calls, which is
/// exactly what "stopped at the boundary without running its remaining deferred calls"
/// forbids, and a thread cannot be unwound from outside through generated frames that are
/// `nounwind`. So the stop is this: the task leaves the round's party, like one that ended,
/// and its thread blocks for ever without touching the program again. Nothing it still owns
/// is released, which is a leak until the process exits -- and the alternative is running
/// the clean-up the backstop is there to skip.
fn stop_here_if_stopped(now: i64, waiting_since: std::time::Instant) -> i64 {
    crate::note_blocked_time(waiting_since.elapsed().as_millis());
    if !crate::own_task_was_stopped() {
        return now;
    }
    leave();
    loop {
        std::thread::park();
    }
}

/// Walk the ten steps and advance the round, with the gate held [8.3].
///
/// Returns the threads step 4 wants started, because starting them is the one thing that
/// must happen *outside* the lock: a task running during the single-threaded phase is
/// ADR-017 rule 2 broken.
///
/// Two callers, which is why this is not inlined into `park`: the last task to arrive, and
/// a task that leaves the party by finishing. The second satisfies the gate by lowering the
/// count rather than by raising it, and a round that could only end the first way would
/// hang whenever the last task to be waited for was one that had already gone.
fn run_the_steps(gate: &mut Gate) -> Vec<Starting> {
    CROSSING.store(true, Ordering::Relaxed);
    gate.trace.clear();
    for step in Step::ALL {
        gate.trace.push(step);
        // The lock is held throughout: the ten steps are a single-threaded phase and every
        // other task is parked, which is ADR-017's rule 2 in code. A step that needs to
        // block on the outside world does it here, where no task is running, which is also
        // where [8.3] puts it.
        cross(step, gate);
    }
    gate.arrived = 0;
    CROSSING.store(false, Ordering::Relaxed);
    std::mem::take(&mut gate.starting)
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
        // 2. "Closing tasks whose grace counter has reached `--grace` are stopped" [8.11].
        Step::Grace => crate::run_the_backstop(),
        // 3. "Tasks that ended are recorded; their queues are discarded and their views
        //    end." Ending a view is [8.12] clause (d): its other holders are charged its
        //    last version at this boundary.
        Step::Ended => crate::record_ended_tasks(),
        // 4. `spawn`'s new tasks are numbered [8.1], and [8.9]'s two program-wide
        //    limits are checked here, in that order.
        Step::Numbered => number_new_tasks(gate),
        // 5. "Messages and answers sent in the round are appended to their receivers'
        //    queues, ordered by the sender's task number and then by send order." Answers
        //    are the reply slice's.
        Step::Messages => crate::message::deliver(),
        // 6. "Published versions become visible" [8.12]. The only place a view's current
        //    version and version number change, which is what makes a version number a
        //    count of *visible* versions however many times the owner published in a round.
        Step::Versions => crate::view::make_versions_visible(),
        // 7. Cancels and signals [8.11]. Phase 6, the ending slice.
        Step::Cancels => apply_cancels(),
        // 8. The failures of tasks that ended [8.6]. So far only of tasks that never
        //    ran: the rest waits on the ending slice.
        Step::Failures => deliver_failures(),
        // 9. "Outside events take effect: input, accepts, connects, expiries of timers and
        //    timeouts, and completions of writes." The expiry of a `sleep` is one of those
        //    timers, and this is where [9.6] puts the one wait a round ever makes. Reads
        //    block in place for now, which is the same round they would complete in with
        //    one task; the replay log [8.7] is Phase 7's and is what makes the distinction
        //    observable.
        Step::Outside => wait_for_a_sleeper(),
        // 10. "The next round begins", which is where [8.4] refreshes every live task's
        //     budget: "At the start of every round each live task's budget is increased by
        //     `N`, capped at `N`".
        Step::Next => {
            // [8.6] puts `Deadlock` "at the end of a round", and this is where that is: every
            // step that could make a task runnable -- messages at 5, cancels at 7, outside
            // events at 9 -- has already run, so what is still blocked is blocked for good.
            detect_deadlock(gate);
            gate.round += 1;
            // "sampled once at the start of each round, so every task sees the same value
            // in a round" [9.6]. Here and nowhere else: a second reading anywhere would be
            // two tasks in one round disagreeing about `now()`.
            crate::time::sample();
            refresh_budgets();
        }
    }
}

/// [8.6]'s `Deadlock`, judged at the end of a round.
///
/// "If at the end of a round every live task is blocked in `await`, `awaitChange` or
/// `awaitEnd`, no message is pending, no outside event is pending ... and no ending step is
/// pending ..., `Deadlock` is raised from the blocked call of the lowest-numbered live task."
///
/// Owed rather than raised: the tasks are parked, and the one that is to receive it is inside
/// a blocking call that will ask `deliver_to_self` the moment it wakes. That is the same
/// delivery point [8.2] uses for a message that did not fit, and it is the only place from
/// which an exception can enter a task without another thread writing its frames.
fn detect_deadlock(gate: &Gate) {
    // A task numbered at this very boundary runs in the round about to begin, so the program
    // is not out of things to do.
    if !gate.starting.is_empty() {
        return;
    }
    // Read first and judge after. Whether one blocked task is really blocked depends on
    // another slot -- `awaitEnd` on a child that ended at this boundary is a task about to
    // wake -- so there is no order in which the question can be answered one slot at a time.
    struct Seen {
        number: i64,
        ended: bool,
        ending: bool,
        reserved: bool,
        runnable: bool,
        parked: Parked,
        has_message: bool,
    }
    let seen: Vec<Seen> = crate::slots_at_boundary()
        .iter_mut()
        .map(|entry| {
            let ended = entry.has_ended();
            // "no ending step is pending (a pending `Closed`, a marked task about to become
            // closing, or a running grace budget)". A marked task is all three cases at once:
            // it is about to become closing, or closing with `Closed` pending and a counter
            // running.
            let ending = !ended && (entry.status().closing || entry.status().marked());
            let number = entry.status().number;
            let reserved = !ended && entry.state_mut().is_none();
            match entry.state_mut() {
                Some(state) => Seen {
                    number,
                    ended,
                    ending,
                    reserved,
                    // An exception already owed, or a child's failure already pending, is
                    // raised the moment this task wakes -- so it is not waiting for anything
                    // that will never come.
                    runnable: state.is_owed_something(),
                    parked: state.parked,
                    has_message: !state.queue_at_boundary().is_empty(),
                },
                None => Seen {
                    number,
                    ended,
                    ending,
                    reserved,
                    runnable: false,
                    parked: Parked::Yielded,
                    has_message: false,
                },
            }
        })
        .collect();

    let mut lowest: Option<i64> = None;
    for task in seen.iter().filter(|t| !t.ended) {
        // A slot a `spawn` reserved: its task starts next round, which is work still to do.
        if task.ending || task.reserved || task.runnable {
            return;
        }
        let waiting = match task.parked {
            // "no message is pending": a task with something receivable is not blocked,
            // whatever it parked as -- step 5 has already appended this round's.
            Parked::Blocked => !task.has_message,
            // [8.3] step 10: a blocked task becomes runnable if "a child it waits for has
            // ended". It ends this round, at step 3, several steps before this one.
            Parked::AwaitingEnd(child) => seen.get(child).is_none_or(|c| !c.ended),
            // [8.3] step 10: "a view it reads has changed or ended". Step 6 has run, so a
            // version published this round is already visible, and an owner that ended was
            // recorded at step 3.
            Parked::AwaitingChange(view, since) => !crate::view::has_news(view, since),
            // Yielded, Repaying, Outside: all runnable or waiting for the outside world.
            _ => false,
        };
        if !waiting {
            return;
        }
        if lowest.is_none_or(|low| task.number < low) {
            lowest = Some(task.number);
        }
    }
    let Some(number) = lowest else {
        // No live task at all: the program is ending, not deadlocked.
        return;
    };
    crate::owe_exception(number, alm_core::Predefined::Deadlock as i64);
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

// -- Spawning [8.1] -------------------------------------------------------------

/// A task body's code address [8.1].
///
/// [8.1] makes a body "a procedure", and [7.2] makes procedures second-class, so the
/// address comes from the `spawn` and is never stored anywhere a program can reach.
///
/// One shape, and not the body's own: abi §5 gives every procedure an `%out` pointer and
/// then one pointer per parameter, and a body has as many parameters as its declaration
/// says. The runtime cannot assemble a call it only learns the width of at run time, so
/// what it calls is the *thunk* the backend writes for each body (abi §12.4), which takes
/// the word block and passes a pointer into it per parameter.
///
/// It was two shapes before arguments existed, one per parameter count, which is the same
/// problem solved by enumeration up to one.
pub(crate) type Body = unsafe extern "C" fn(*mut i64, *const i64) -> i32;

/// One argument of a `spawn`, as abi §12.4 lays it out.
///
/// `kind` is 0 for a word passed through, 1 for a `mailbox` -- also a word, but one that
/// names a task and makes the new one a holder of it [8.10] -- and 2 for a graph copied
/// through `ty`. A mailbox and an `int` are indistinguishable without it, and the holder
/// graph is built from exactly the mailboxes.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SpawnArg {
    word: i64,
    kind: i64,
    ty: *const crate::TypeDesc,
}

/// What a parameter is bound to once its task exists.
///
/// A copy cannot be adopted at the `spawn`: [8.1] copies an argument "as a message is
/// copied", and a message's objects belong to the *receiving* task's table, which step 4
/// has not made yet. So the copy travels detached, exactly as a message does.
pub(crate) enum Argument {
    /// A scalar, a `reply` or a `view`: "`reply` and `view` values are copied by identity"
    /// [8.1], and a word is its own identity.
    Word(i64),
    /// A `mailbox of R`, carrying the registry slot of the task it names: the new task
    /// becomes a holder of that task [8.10], which step 4 records once it has a slot of
    /// its own to record.
    Link { word: i64, held: usize },
    /// Plain data, "copied as a message is copied (8.2)" [8.1].
    Graph(crate::message::Copied),
    /// A `view of R`: one word, and the new task becomes a holder of the view [8.12].
    View(i64),
    /// A `File`, a `Listener` or a `publisher of R`: one word, and the caller's place is
    /// cleared once the call has succeeded [8.1], [8.12].
    ///
    /// The place travels with the word rather than being emptied at the call site, because
    /// "the variable becomes `nil` when the call succeeds" -- a `spawn` that raised after
    /// the caller had emptied its own variable would have lost the file to nobody.
    Moved { word: i64, place: *mut i64 },
}

// Sound for the reason `Copied` is `Send`: a moved argument's place belongs to the calling
// task's frame, and only the calling thread -- inside this call -- ever writes through it.
unsafe impl Send for Argument {}

/// A task numbered at this boundary whose thread has not been started yet.
struct Starting {
    slot: usize,
    number: i64,
    body: Body,
    /// The bound parameters, in declaration order, ready for the thunk (abi §12.4). Built
    /// at step 4, because the inbox word and the adopted roots are both the child's.
    words: Vec<i64>,
}

/// A failure that a boundary has to deliver [8.3] step 8, [8.6].
///
/// Queued rather than written straight into the parent, because the parent is a task like
/// any other: writing to its state from the thread that noticed is ADR-017 rule 1 broken
/// unless that thread is running the steps. [8.3] already puts failure handling at a
/// boundary, so the queue is where the specification says it is.
struct Birth {
    /// The slot to empty. A task that failed before it ran has state but no thread.
    slot: usize,
    number: i64,
    exception: i64,
}

static FAILURES: Mutex<Vec<Birth>> = Mutex::new(Vec::new());

/// Slots `disown` named before step 4 had filled them [8.10].
///
/// A `disown` in the round of the `spawn` names a slot the registry does not hold yet: the
/// vector grows only at step 4 (ADR-017 rule 3), so there is no `Status` to write the flag
/// into. Writing it into `None` is what the first version did, and the disown was simply
/// lost -- the child's failure then arrived at the parent, which had said it would not look.
static DISOWNED_EARLY: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// Record a disown of a slot that does not exist yet, for step 4 to apply.
fn disown_when_filled(slot: usize) {
    DISOWNED_EARLY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(slot);
}

/// A task created in this round and not yet numbered [8.1].
struct Pending {
    /// The registry slot this `spawn` reserved. Fixed at `spawn`, because the handle it
    /// returns names it, and *not* the task's number: numbers are assigned below in an
    /// order that has nothing to do with which thread got to the counter first.
    slot: usize,
    /// The creator's number, which [8.1] orders by first.
    creator: i64,
    /// The creator's registry slot, for `status.parent` [8.11]. The slot and not the
    /// number, because the closure walks the registry and a number is not an index.
    creator_slot: usize,
    /// The creator's own count of the tasks it has created, which [8.1] orders by second.
    /// Per-creator and not global, so it does not depend on which task ran first.
    order: u64,
    body: Body,
    /// True when word 0 of the block is the task's own inbox, which only step 4 knows the
    /// handle of [8.1].
    inbox: bool,
    args: Vec<Argument>,
}

/// Tasks created in this round, waiting for step 4.
///
/// A separate lock from the gate: a `spawn` happens while the program is running, and the
/// gate is held only by the boundary. Taken by step 4 and emptied there.
static PENDING: Mutex<Vec<Pending>> = Mutex::new(Vec::new());

/// The next free registry slot.
///
/// `spawn` reserves one here and step 4 fills it, which is ADR-017 rule 3: the vector
/// itself is only touched while everything is parked, so a reservation is a number and
/// not a push. Starts at 1 because slot 0 is the initial task's.
static NEXT_SLOT: AtomicUsize = AtomicUsize::new(1);

/// How many registry slots have been reserved, which bounds any handle that can exist.
pub(crate) fn reserved_slots() -> usize {
    NEXT_SLOT.load(Ordering::Relaxed)
}

/// Has this task a child that step 4 has not numbered yet?
///
/// `children_have_ended` reads the registry, where a task created in the current round is
/// not yet to be found, so on its own it would answer "yes, all of them" about a task whose
/// `spawn` has only just run. Asked together with it, this is the whole question [8.11]'s
/// hold-back has to ask.
pub(crate) fn has_pending_children(slot: usize) -> bool {
    PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|p| p.creator_slot == slot)
}

/// Create a task [8.1] and return the handle word for it.
///
/// The task is not numbered, has no state and has no thread yet: all three are step 4's,
/// because [8.1] puts them there — "Numbers are assigned at the boundary at the end of the
/// round in which tasks are created, ordered by the creator's number and then by creation
/// order". What a `spawn` does now is reserve a slot and record what to make of it.
pub(crate) fn create(body: Body, inbox: bool, args: Vec<Argument>) -> i64 {
    let slot = NEXT_SLOT.fetch_add(1, Ordering::Relaxed);
    let block = crate::task();
    let creator_slot = crate::own_slot();
    let order = {
        // The creator's own counter, so that two tasks spawning in the same round cannot
        // interleave into each other's order.
        let n = crate::state().spawned;
        crate::state().spawned = n + 1;
        n
    };
    PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(Pending {
            slot,
            creator: block.number,
            creator_slot,
            order,
            body,
            inbox,
            args,
        });
    // The generation a handle carries is the one the slot will have once step 4 fills it,
    // and a slot is filled once per reservation, so it is this slot's count of fills plus
    // one. A fresh slot has never been filled, hence 1.
    handle_word(slot, 1)
}

/// `(slot << 32) | generation`, as abi §12.3 packs a `File` and §11 packs a tap.
fn handle_word(slot: usize, generation: i64) -> i64 {
    ((slot as i64) << 32) | generation
}

/// Step 4 of the boundary [8.1], [8.9]: number the round's new tasks and check the two
/// program-wide limits.
///
/// The order is [8.1]'s, "ordered by the creator's number and then by creation order", and
/// it is what makes the outcome independent of which task ran first: the arrival order at
/// `PENDING` is whatever the threads did, and nothing downstream may depend on it.
fn number_new_tasks(gate: &mut Gate) {
    let mut pending = std::mem::take(&mut *PENDING.lock().unwrap_or_else(|e| e.into_inner()));
    if pending.is_empty() {
        return;
    }
    pending.sort_by_key(|p| (p.creator, p.order));
    let table = crate::slots_at_boundary();
    // The reservations are slot numbers, so the vector has to reach them before any can
    // be filled. Gaps are possible in principle -- a reservation whose `spawn` raised --
    // and an empty slot is simply a task that is not there.
    let want = pending.iter().map(|p| p.slot + 1).max().unwrap_or(0);
    while table.len() < want {
        table.push(crate::Slot::reserved());
    }
    // "The number of live tasks at once is limited by `--tasks` (8.9), and the sum of their
    // live sizes by `--total-memory`. Both are checked at the boundary that numbers the
    // round's new tasks, in that same order" [8.1]. Counted over the table as it stands,
    // before any of the new ones is in it.
    let mut live = table.iter().filter(|slot| !slot.is_empty()).count();
    let total: i64 = table
        .iter_mut()
        .filter_map(crate::Slot::state_mut)
        .fold(0i64, |sum, state| {
            sum.saturating_add(state.block_at_boundary().live)
        });
    let tasks_allowed = crate::option("tasks").max(1) as usize;
    let memory_allowed = crate::option("total_memory");

    for p in pending {
        gate.highest_number += 1;
        let number = gate.highest_number;
        let generation = table[p.slot].fill(crate::TaskState::new(number));
        table[p.slot].status_mut().parent = p.creator_slot;
        table[p.slot].status_mut().number = number;
        // A `disown` from the round of the `spawn`, which had no slot to write into.
        if DISOWNED_EARLY
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&p.slot)
        {
            table[p.slot].status_mut().disowned = true;
        }
        // [8.1]: "A task's number is therefore always greater than its parent's", which
        // [8.10] then relies on -- "A task waits only for tasks with greater numbers, so
        // the waits cannot form a cycle." It holds because numbers are handed out in
        // increasing order and a creator was numbered in an earlier round or earlier in
        // this one, but it is the premise of the whole termination argument, so it is
        // checked rather than assumed.
        debug_assert!(
            number > p.creator,
            "task {number}'s parent is task {}, which is not a lower number [8.1]",
            p.creator
        );
        debug_assert_eq!(
            generation, 1,
            "a slot is filled once per reservation, which is what `create` promised the handle"
        );
        // "A task that would exceed either limit is numbered and then fails at once with
        // `OutOfMemory`" [8.1]. Numbered first and then failed, not refused: the number is
        // spent either way, so what the parent sees of the ordering does not depend on
        // whether the limit was hit.
        //
        // A new task's own contribution to the sum is nothing -- [8.1] gives it "its own
        // heap", and a fresh heap is empty -- so what `--total-memory` refuses here is a
        // task created while the program is already at the cap. The other half of
        // ADR-015, failing *running* tasks "in descending number order" once their own
        // growth takes the sum over, is the ending slice's: stopping a task that is
        // running is cancel, and cancel does not exist yet.
        let over_tasks = live + 1 > tasks_allowed;
        let over_memory = memory_allowed > 0 && total >= memory_allowed;
        if over_tasks || over_memory {
            fail_at_birth(p.slot, number, alm_core::Predefined::OutOfMemory as i64);
            continue;
        }
        live += 1;
        // The parameters, in declaration order. Only here can they be built: word 0 is the
        // child's own inbox handle, which the `fill` above has just decided, and a copied
        // argument's objects belong to the child's table, which did not exist at the
        // `spawn`. A copy that does not fit the child's limit fails the *child*, not its
        // creator: [8.5] charges a message to the task that receives it, and [8.1] copies
        // an argument "as a message is copied".
        let mut words = Vec::with_capacity(p.args.len() + usize::from(p.inbox));
        if p.inbox {
            words.push(handle_word(p.slot, generation));
        }
        let mut refused = false;
        for a in p.args {
            match a {
                Argument::Word(w) => words.push(w),
                // Moved at the call, where the caller's variable was emptied. Nothing is
                // left to do but hand the word on -- except for a `publisher`, whose view
                // the new task now owns: [8.12] clause (d) charges "the set of tasks that
                // were given it, by a message or a `spawn` argument, and the owner", and
                // the owner has just changed.
                Argument::View(word) => {
                    crate::view::note_holder(word, p.slot);
                    words.push(word);
                }
                Argument::Moved { word, place: _ } => {
                    crate::view::move_owner(word, p.slot);
                    words.push(word);
                }
                // "The runtime records them when `spawn` is called" [8.10] -- recorded
                // here, at the boundary, because the holder is the *new* task and a slot
                // is a task only once step 4 has filled it. The judgement that let it
                // through was made at the call, where "the state at the start of the
                // round" is what a running thread can see.
                Argument::Link { word, held } => {
                    if let Some(slot) = crate::slots_at_boundary().get_mut(held) {
                        // [8.10]: "Every holder has a greater task number than the task it
                        // holds a link to." It holds because a link reaches a task only as
                        // an argument of a `spawn` *that task's holder made*, and a child
                        // outnumbers its parent -- the same premise the waits rest on.
                        debug_assert!(
                            slot.state_mut()
                                .is_none_or(|held| held.block.number < number),
                            "task {number} holds a link to a task with a greater number \
                             [8.10]"
                        );
                        slot.status_mut().holders.push(p.slot);
                    }
                    words.push(word);
                }
                Argument::Graph(copied) => {
                    let state = crate::live_task_at_boundary(p.slot)
                        .expect("the slot was filled immediately above");
                    match crate::message::adopt_into(state, p.slot, copied) {
                        Some(root) => words.push(root as i64),
                        None => {
                            refused = true;
                            break;
                        }
                    }
                }
            }
        }
        if refused {
            // The task is numbered and exists; it simply cannot be given what it was
            // spawned with. [8.1] fails such a task "at once with `OutOfMemory`", which is
            // the same treatment as one over a program-wide limit.
            fail_at_birth(p.slot, number, alm_core::Predefined::OutOfMemory as i64);
            live -= 1;
            continue;
        }
        gate.starting.push(Starting {
            slot: p.slot,
            number,
            body: p.body,
            words,
        });
    }
    // Every live task is a party to the next boundary [8.3]: "When every task has stopped,
    // the round ends", and a task that has not started has not stopped.
    gate.expected += gate.starting.len();
}

/// A task that is over one of the two program-wide limits: numbered, then failed, and
/// never run [8.1], [8.9], ADR-015.
///
/// Its slot is emptied, so nothing counts it as live and no thread is started for it, and
/// the failure is left for its creator, which [8.1] routes "at `sync`, `await` or
/// `awaitChange` like any other failure of a child (8.6)".
fn fail_at_birth(slot: usize, number: i64, exception: i64) {
    FAILURES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(Birth {
            slot,
            number,
            exception,
        });
}

/// Step 8 of the boundary [8.3]: "The failures of tasks that ended are handled."
///
/// Only the failures of tasks that never ran, so far: a task over a limit [8.1] and one
/// whose thread the system refused. The failures of tasks that *ran* need the ending
/// slice, which is what decides when a task has ended at all.
fn deliver_failures() {
    // A task the limits refused at step 4 [8.1]. It has state but never had a thread, so
    // there is no report record for it and nothing it can still own -- which is why this is
    // the one failure with no report of its own.
    let births = std::mem::take(&mut *FAILURES.lock().unwrap_or_else(|e| e.into_inner()));
    for birth in births {
        let table = crate::slots_at_boundary();
        let Some(entry) = table.get_mut(birth.slot) else {
            continue;
        };
        entry.empty();
        entry.end();
        let status = entry.status_mut();
        status.failed = true;
        status.exception = birth.exception;
        status.number = birth.number;
        // Deliberately *not* marked handled: the pending-failure rules below are the same
        // for it as for any other failure, and short-circuiting them here is what made
        // `--tasks 1` exit 1 with nothing printed -- the parent was never told, so it never
        // caught the `OutOfMemory` [8.1] promises it. All this loop does is end the task and
        // record what it failed with; there is no report only because a task that never ran
        // captured none.
    }

    // "When a failed task has ended, its failure is handled at step 8 of the boundary"
    // [8.6]. In task-number order, because the rule between two of them is "the
    // lowest-numbered one takes that place", and that cannot be decided one at a time.
    let mut failed: Vec<(i64, usize)> = crate::slots_at_boundary()
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.has_ended() && entry.status().failed && !entry.status().handled)
        .map(|(slot, entry)| (entry.status().number, slot))
        .collect();
    failed.sort_unstable();
    for (number, slot) in failed {
        handle_failure(slot, number);
    }
}

/// One failed task, at step 8 [8.6].
///
/// The report first and unconditionally -- "This happens for every failure, whatever happens
/// to it next" -- and then the question of whether anybody will ever be told.
fn handle_failure(slot: usize, number: i64) {
    let table = crate::slots_at_boundary();
    let (parent_slot, exception, disowned) = {
        let status = table[slot].status();
        (status.parent, status.exception, status.disowned)
    };
    let parent_number = table.get(parent_slot).map_or(0, |e| e.status().number);
    if let Some(state) = table[slot].state_mut()
        && let Some(record) = crate::report::held_by(state)
    {
        crate::report::write_failure(record, parent_number);
    }
    table[slot].status_mut().handled = true;

    // "A disowned child's failure is exempt" [8.6]: nobody is going to be told, and nobody
    // was meant to be, so it is settled where it stands.
    if disowned {
        table[slot].status_mut().settled = true;
        return;
    }
    // "If the parent is not marked, the child has not been disowned and the parent has no
    // pending failure, the failure becomes the parent's pending failure." A marked parent is
    // on its way out: [8.6] says of this case that the failure "is not raised, and it is
    // therefore undelivered and sets the exit status: a failure at shutdown is never
    // silent".
    let parent_marked = table
        .get(parent_slot)
        .is_none_or(|e| e.has_ended() || e.status().marked());
    if parent_marked {
        return;
    }
    let took = table
        .get_mut(parent_slot)
        .and_then(crate::Slot::state_mut)
        .is_some_and(|state| state.fail_child(slot, number, exception));
    // A failure that did not take the pending place is one nobody will raise. It stays
    // unsettled, which is exactly [8.6]'s "Any other failure is not raised" followed by its
    // effect on the exit status.
    let _ = took;
}

/// Start the threads of the tasks step 4 numbered.
///
/// A thread that cannot be created is the one case where the task is already numbered and
/// already counted as a party to the next boundary. Both have to be undone, or the gate
/// waits for a task that will never arrive -- a hang, and the worst available failure. So
/// the task is failed exactly as one over `--tasks` is, which is the same situation seen
/// from the other side: the system will not give us the thread.
fn start_threads(starting: Vec<Starting>) {
    for task in starting {
        let Starting {
            slot,
            number,
            body,
            words,
        } = task;
        if std::thread::Builder::new()
            .spawn(move || run_task(slot, body, words))
            .is_ok()
        {
            continue;
        }
        fail_at_birth(slot, number, alm_core::Predefined::OutOfMemory as i64);
        let mut gate = BOUNDARY.gate.lock().unwrap_or_else(|e| e.into_inner());
        gate.expected = gate.expected.saturating_sub(1);
        let satisfied = gate.expected > 0 && gate.arrived >= gate.expected;
        let next = if satisfied {
            run_the_steps(&mut gate)
        } else {
            Vec::new()
        };
        drop(gate);
        // Lowering the count can satisfy the gate on its own, so whoever is waiting has to
        // be given the chance to notice.
        BOUNDARY.next_round.notify_all();
        start_threads(next);
    }
}

/// One task, from its first round to its last [8.1].
///
/// Runs on its own thread, which is ADR-009's decision. The task is already numbered and
/// its state is already in the registry -- step 4 did both -- so the first thing to do is
/// to bind this thread to it, and then the body is an ordinary call.
fn run_task(slot: usize, body: Body, words: Vec<i64>) {
    crate::bind_thread_to(slot);
    // Before the body's first instruction: the order in which a round's new tasks get going
    // is the operating system's, and a program may not see it.
    crate::jitter::perturb();
    // Sound: `body` is the code address of a procedure of exactly this shape, taken by
    // `ProcOf` from a name the checker resolved [8.1], and the shape was chosen at the
    // `spawn` from that same signature.
    //
    // `%out` is null because a task body has no result: [8.1] says "a task finishes, it
    // does not return a value to its parent", and the checker rejects a body that declares
    // one. Null and not a scratch word, for the reason abi §5 gives: a scratch word would
    // let a `ret` that should not exist go unnoticed.
    //
    // The words outlive the call because they are this frame's: abi §5 hands a callee a
    // pointer to the caller's *place* for each parameter, so a body that assigns to one
    // assigns into this vector, and a vector dropped at the call would be a parameter
    // whose storage the task outlives.
    let status = unsafe { body(std::ptr::null_mut(), words.as_ptr()) };
    crate::finish_task(status);
    crate::mark_finished();
    crate::mark_returned();
    // One last boundary before leaving, so that step 1 writes this task's buffered output
    // in task-number order [8.3] rather than this thread writing it in finishing order --
    // and then as many more as it takes for step 3 to record this task as ended, which it
    // does only once every task this one started has ended [8.11]. The thread cannot leave
    // before that: leaving takes it out of the round's party, and a parent waiting in
    // `awaitEnd` would then wait for an end nobody will record.
    loop {
        crate::park();
        if crate::registry()
            .get(slot)
            .is_some_and(crate::Slot::has_ended)
        {
            break;
        }
    }
    crate::close_task_files();
    leave();
}

/// A task that has finished leaves the party [8.3].
///
/// Step 3 is where [8.3] records tasks that ended, and it will own this when the ending
/// slice exists. It cannot wait until then: a task whose thread has returned will never
/// arrive at the gate again, and a gate still counting it waits for ever.
///
/// Lowering `expected` can satisfy the gate on its own -- every other task may already be
/// parked, waiting for this one -- so the round has to be able to end from here too.
fn leave() {
    let mut gate = BOUNDARY.gate.lock().unwrap_or_else(|e| e.into_inner());
    gate.expected = gate.expected.saturating_sub(1);
    if gate.expected > 0 && gate.arrived >= gate.expected {
        let starting = run_the_steps(&mut gate);
        drop(gate);
        BOUNDARY.next_round.notify_all();
        start_threads(starting);
        return;
    }
    drop(gate);
    BOUNDARY.next_round.notify_all();
}

// -- The entry point (abi §12) ---------------------------------------------------

/// Wait until every task but this one has ended [8.11].
///
/// `expected` is exactly the count of tasks the next boundary waits for, so once this task
/// has left the party it is the count of the others. [8.11] makes this the first half of
/// ending -- "everything it started ends first" -- and the initial task's `main` is the
/// one caller until cancel exists to make it general.
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn wait_until_no_tasks() {
    // One boundary first, even when this is the only task left. A `spawn` in the last
    // round has a task that step 4 has not numbered yet, and leaving without crossing
    // would mean a task created and then neither run nor failed -- [8.1] numbers it "at
    // the boundary at the end of the round in which tasks are created", and this is the
    // end of that round.
    crate::park();
    leave();
    let mut gate = BOUNDARY.gate.lock().unwrap_or_else(|e| e.into_inner());
    while gate.expected > 0 {
        gate = BOUNDARY
            .next_round
            .wait(gate)
            .unwrap_or_else(|e| e.into_inner());
    }
}

/// Step 9's one wait on the clock [9.6].
///
/// "A round does not wait for time to pass unless every task is blocked and a sleeper is
/// the next thing due; then the program waits until the earliest wake-up time."
///
/// Three conditions, and each of them is a sentence of [9.6] or [8.3]:
///
/// - *every task is blocked*: nothing parked as `Yielded` or `Repaying`, which [8.3] calls
///   runnable, and nothing owed an exception, which is runnable for the same reason
///   `detect_deadlock` treats it so -- it raises the moment the task wakes.
/// - *a sleeper is the next thing due*: at least one task in `sleep`, with a deadline the
///   round's clock has not reached.
/// - and no task in `sleepRounds`, because "A task in `sleepRounds` does not wait for time:
///   when every task is blocked or sleeping by rounds, the rounds go on at once".
///
/// A task created at step 4 is not consulted: it runs in the round about to begin, so the
/// program has work to do and nothing waits.
///
/// The wait happens with the gate held, which is where [8.3] puts a step that blocks on the
/// outside world: every task is parked, so nothing runs while the process sleeps.
fn wait_for_a_sleeper() {
    let mut earliest: Option<i64> = None;
    for entry in crate::slots_at_boundary().iter_mut() {
        if entry.has_ended() {
            continue;
        }
        let Some(state) = entry.state_mut() else {
            // A slot a `spawn` reserved: its task runs next round.
            return;
        };
        if state.is_owed_something() {
            return;
        }
        match state.parked {
            Parked::Sleeping(deadline) => {
                if earliest.is_none_or(|soonest| deadline < soonest) {
                    earliest = Some(deadline);
                }
            }
            // Blocked on something this boundary may already have settled, or on the
            // outside world. Either way the clock is not what it is waiting for.
            Parked::Blocked
            | Parked::Outside
            | Parked::AwaitingEnd(_)
            | Parked::AwaitingChange(_, _) => {}
            // Runnable, or sleeping by rounds: the next round starts at once.
            Parked::Yielded | Parked::Repaying | Parked::SleepingRounds(_) => return,
        }
    }
    let Some(deadline) = earliest else {
        return;
    };
    let now = crate::time::clock();
    if deadline <= now {
        // The sleeper is already due; the round about to begin is the one it wakes in.
        return;
    }
    #[allow(clippy::cast_sign_loss)]
    let wait = (deadline - now) as u64;
    std::thread::sleep(std::time::Duration::from_millis(wait));
}

/// `now()`, `round()`, `sleep(ms)` and `sleepRounds(n)` [9.6].
///
/// `now` and `random` are in `time.rs`, which answers without touching the scheduler.
/// These two park, and parking is this module's.
///
/// `sleep(ms)` blocks "until the first round that starts at or after `now() + ms`". The
/// deadline is worked out once, from the round's own clock reading, and then the task
/// parks until a round's sample has reached it. Overflow saturates: a deadline past the
/// end of the clock is one no round will reach, which is what a program asking to sleep
/// for the age of the universe asked for.
#[unsafe(export_name = "alm.std.sleep")]
pub unsafe extern "C" fn sleep(_out: *mut u8, ms: *const i64) -> i32 {
    // Sound: a place of the caller's.
    let ms = unsafe { ms.read() };
    if ms < 0 {
        // "A negative `ms` raises `NegativeSize`" [9.6].
        crate::raise(alm_core::Predefined::NegativeSize);
        return abi::status::RAISED;
    }
    if crate::share::refused() {
        // [4.2] refuses `sleep` in a `share` initializer: there is no round to wake in.
        // After the sign check, so that the exception a program sees for `sleep(_1)` is
        // the one the argument earns wherever it is written.
        return abi::status::RAISED;
    }
    if ms == 0 {
        // "`sleep(0)` is the same as `sync()`" [9.6] -- the same call, so that the
        // interruption point and the delivery of a child's failure are not two behaviours.
        return unsafe { sync() };
    }
    let deadline = crate::time::clock().saturating_add(ms);
    loop {
        if crate::time::clock() >= deadline {
            return abi::status::OK;
        }
        crate::park_as(Parked::Sleeping(deadline));
        let status = deliver_to_self();
        if status != abi::status::OK {
            return status;
        }
    }
}

/// `sleepRounds(n)` [9.6]: "blocks the task until the start of round `round() + n`".
///
/// "It is an interruption point and raises `BadContext` in an initializer." An interruption
/// point is what `deliver_to_self` makes every park into: a closing task has `Closed` raised
/// there, ahead of everything ready.
#[unsafe(export_name = "alm.std.sleepRounds")]
pub unsafe extern "C" fn sleep_rounds(_out: *mut u8, n: *const i64) -> i32 {
    // Sound: a place of the caller's.
    let n = unsafe { n.read() };
    if n < 0 {
        // "A negative `n` raises `NegativeSize`" [9.6].
        crate::raise(alm_core::Predefined::NegativeSize);
        return abi::status::RAISED;
    }
    if crate::in_share_initializer() {
        // "raises `BadContext` in an initializer" [9.6], said there in so many words --
        // which is why this one does not go through `share::refused`.
        crate::raise(alm_core::Predefined::BadContext);
        return abi::status::RAISED;
    }
    if n == 0 {
        // "`sleepRounds(0)` is the same as `sync()`" [9.6].
        return unsafe { sync() };
    }
    let target = round().saturating_add(n);
    loop {
        if round() >= target {
            return abi::status::OK;
        }
        crate::park_as(Parked::SleepingRounds(target));
        let status = deliver_to_self();
        if status != abi::status::OK {
            return status;
        }
    }
}

/// `round()` [9.6]: "the number of the current round as a `Round`".
///
/// 0 in a `share` initializer, which [9.6] states and [4.2] agrees with: an initializer
/// runs before round 1, so there is no round it is in. Not refused there -- reading is
/// allowed in an initializer, and this is a reading.
#[unsafe(export_name = "alm.std.round")]
pub unsafe extern "C" fn round_entry(out: *mut *mut u8) -> i32 {
    let n = if crate::in_share_initializer() {
        0
    } else {
        round()
    };
    let object = crate::dec::write(&alm_core::decimal::Decimal::from_i64(n));
    if object.is_null() {
        return abi::status::RAISED;
    }
    // Sound: the caller's place for a reference.
    unsafe { out.write(object) };
    abi::status::OK
}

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
    if crate::share::refused() {
        // "`sync` ... raise[s] `BadContext`" in a `share` initializer [4.2]. The whole
        // task group is refused there: an initializer runs before round 1, so there is no
        // round for it to yield to and no task for it to talk to.
        return abi::status::RAISED;
    }
    crate::park();
    // [8.6] makes `sync` one of the three places a child's failure reaches its parent:
    // "the parent observes it at `sync`, `await` or `awaitChange`". Taken after the park,
    // not before: a failure recorded at the boundary this call just crossed is one this
    // call has to deliver, and reading first would hold it back a round.
    //
    // This task's own owed exception comes before a child's failure. [8.2] hands a send
    // that did not fit to "its sender's next return from `sync` or `await`" and [8.6]
    // delivers a child's failure at the same place, and neither says which wins when both
    // are waiting. The task's own is taken first because it is the task's own mistake; the
    // child's failure stays pending and reaches the next delivery point.
    deliver_to_self()
}

/// What a return from `sync` or `await` has to raise before it answers [8.2], [8.6].
///
/// Factored out because [8.6] names three delivery points and they must agree about the
/// order: a version of this inside `sync` alone would have let `await` deliver a child's
/// failure and the task's own owed exception in the other order, which is a difference in
/// *which* exception a program sees, not in when.
fn deliver_to_self() -> i32 {
    // "A closing task has `Closed` pending" and "It wins over everything that is ready"
    // [8.11]. First, therefore, and ahead of the two exceptions below as well: a task that
    // is closing is on its way out, and handing it a child's failure instead would be
    // telling it about work it will not do anything with. [8.11] says it wins over what is
    // *ready*; the order against a pending exception is not stated, and this is the choice.
    //
    // Sticky by construction: nothing clears the flag, so "a handler that catches it does
    // not clear it, and it is raised again at the next interruption point until the body
    // ends". The suppression inside deferred calls is the other flag's doing, which is how
    // the body ever gets to run them.
    if crate::closing_here() {
        crate::raise(alm_core::Predefined::Closed);
        return abi::status::RAISED;
    }
    if let Some(exception) = crate::state().take_owed() {
        crate::raise_indexed(exception);
        return abi::status::RAISED;
    }
    if let Some(failure) = crate::state().take_failure() {
        // Raised in the parent, which is delivery [8.6]: the child's failure will not set
        // the exit status, whatever the parent now does with it.
        crate::settle_failure(failure.slot);
        crate::raise_indexed(failure.exception);
        return abi::status::RAISED;
    }
    abi::status::OK
}

/// `send(mb, m)` -- [8.2]: "It copies the objects reachable from `m` at the moment of the
/// call, so later changes by the sender do not affect the message."
///
/// The copy happens here, in the sending round, and the boundary is what appends it (step
/// 5). Copying at delivery instead would read the sender's objects a round after the call,
/// which is the one thing the sentence above forbids.
///
/// # Safety
/// `target` is a place holding a `task of R` or a `mailbox of R`, `root` a place holding a
/// `ref R`, and `ty` the descriptor of `R` (abi §13).
#[unsafe(export_name = "alm.std.send")]
pub unsafe extern "C" fn send(
    _out: *mut i64,
    target: *const i64,
    root: *const *mut u8,
    ty: *const crate::TypeDesc,
) -> i32 {
    crate::jitter::perturb();
    if crate::share::refused() {
        return abi::status::RAISED;
    }
    // Sound: both are places of the caller's, as abi §5 lays one out.
    let handle = unsafe { target.read() };
    let payload = unsafe { root.read() };
    if handle == 0 {
        // [8.10], [8.2]: "The zero value is `nil`, and using it raises `NilReference`."
        crate::raise(alm_core::Predefined::NilReference);
        return abi::status::RAISED;
    }
    let Some(to) = crate::slot_of_handle(handle) else {
        // [8.2]: "Sending to a task that ended in an earlier round raises `DeadTask`."
        crate::raise(alm_core::Predefined::DeadTask);
        return abi::status::RAISED;
    };
    // Sound: `payload` is a live object of this task's, or null, and a message type's graph
    // is a tree [8.2].
    let Some(copied) = (unsafe { crate::message::copy(payload, ty) }) else {
        crate::raise(alm_core::Predefined::OutOfMemory);
        return abi::status::RAISED;
    };
    // [8.4] prices `send` at "the copy price of the objects ... copied", and the price is
    // not knowable before the walk: the graph's shape is the run's. Charged after the copy
    // and before the call returns, which is where an operation that "cannot be interrupted"
    // pays [8.4].
    let status = crate::alm_charge(copied.price());
    if status != abi::status::OK {
        crate::message::discard(copied);
        return status;
    }
    let state = crate::state();
    let order = state.sent;
    state.sent += 1;
    let from = state.block.number;
    crate::message::pend(to, from, order, copied);
    abi::status::OK
}

/// `receive(inbox, m)` -- [8.2]: "removes the oldest receivable message, assigns it to the
/// variable `m` and returns true. If there is none, it leaves `m` unchanged and returns
/// false. It never waits."
///
/// # Safety
/// `inbox` is a place holding this task's `inbox of R`, `out` the place for the `bool`
/// result, and `m` the variable the message is assigned to.
#[unsafe(export_name = "alm.std.receive")]
pub unsafe extern "C" fn receive(
    out: *mut i64,
    inbox: *const i64,
    m: *mut *mut u8,
    ty: *const crate::TypeDesc,
) -> i32 {
    if crate::share::refused() {
        return abi::status::RAISED;
    }
    // The inbox value is this task's own and says so: [8.2] makes an `inbox` usable "only
    // by the task that owns it", and the checker enforces that a program cannot name
    // another task's. Reading it here is what makes a mismatch loud rather than silent.
    let named = unsafe { inbox.read() };
    if named != crate::own_inbox() {
        crate::raise(alm_core::Predefined::NilReference);
        return abi::status::RAISED;
    }
    match crate::message::receive() {
        Some(root) => {
            // "assigns it to the variable `m`", and `m` is an owning place, so whatever it
            // held is released first -- [7.6]: "overwriting a non-`nil` owner releases what
            // it held". The release is done here rather than emitted around the call
            // because only the result says whether there is an assignment at all: a
            // lowering that released beforehand would free the caller's previous message
            // on a receive that found nothing, and one that released afterwards would need
            // to branch on the result to know whether to.
            //
            // Charged as [8.4] charges any release, one step per object, by the same
            // `alm_release` the compiler would have called.
            let freed = unsafe { crate::alm_release(m, ty) };
            let status = crate::alm_charge(freed);
            if status != abi::status::OK {
                // The release happened and the message is still ours. Writing it would
                // hand the caller a value while its `receive` reports a raise, so it goes
                // back on the front of the queue: `receive` either answers a message or
                // leaves it receivable, never neither.
                crate::message::unreceive(root);
                return status;
            }
            unsafe { m.write(root) };
            unsafe { out.write(1) };
        }
        // "it leaves `m` unchanged and returns false" -- so nothing is written to `m`, not
        // even `nil`. A runtime that cleared it would release the caller's previous
        // message on a failed receive.
        None => unsafe { out.write(0) },
    }
    abi::status::OK
}

/// `await(inbox, m)` -- [8.2]: "does the same, but if no message is receivable it blocks
/// the task until the first round in which one is".
///
/// A loop around `receive`, parking once per round. Parking and *then* looking is what
/// makes it "the first round in which one is": a message sent in this round becomes
/// receivable at step 5 of the boundary this park crosses [8.3], so a look before the park
/// would answer with the queue as it stood a round ago -- and `await` would differ from
/// `receive` only in spelling.
///
/// Three things end the wait: a message, this task's own owed exception, and a child's
/// failure. [8.6] makes `await` one of the three places a failure "is raised in the
/// parent", so a parent waiting for a message it will never get because its child failed
/// hears about the failure rather than waiting for ever.
///
/// What is **not** here is the fourth: `Closed`, which [8.11] makes `await` an interruption
/// point for, and `Deadlock`, which [8.6] raises when "every task is blocked and no
/// outside event is pending". Until those exist, an `await` that nothing can satisfy waits
/// through empty rounds for ever. The gate advances -- a parked task is a task that has
/// stopped -- so this is a program that does not finish rather than one that hangs on a
/// lock, which is the better of the two failures to have while the slices arrive.
///
/// # Safety
/// As `receive`: all four are places of the caller's (abi §5).
#[unsafe(export_name = "alm.std.await")]
pub unsafe extern "C" fn await_message(
    out: *mut i64,
    inbox: *const i64,
    m: *mut *mut u8,
    ty: *const crate::TypeDesc,
) -> i32 {
    if crate::share::refused() {
        return abi::status::RAISED;
    }
    loop {
        // "At `await`, `awaitEnd` and `awaitChange` it is raised even if a message is
        // receivable ... and the queued messages are discarded" [8.11]. Asked before the
        // queue is looked at, because a `receive` that answered first would hand the task a
        // message instead of the `Closed` that wins over it.
        if crate::closing_here() {
            crate::discard_own_queue(ty);
            crate::raise(alm_core::Predefined::Closed);
            return abi::status::RAISED;
        }
        // [8.11]'s grace budget: "When it reaches `--grace-time`, the blocking call the
        // task is in raises `Timeout`, and so does every later blocking call it makes."
        // This is the call a clean-up blocks in -- `Closed` is suppressed there, so the
        // check above does not fire -- which is the whole case the budget exists for.
        if crate::grace_time_used_up() {
            crate::raise(alm_core::Predefined::Timeout);
            return abi::status::RAISED;
        }
        // Sound: the caller's places, exactly as `receive` requires them.
        let status = unsafe { receive(out, inbox, m, ty) };
        if status != abi::status::OK {
            return status;
        }
        // Sound: `out` is the caller's place for the `bool` result, which `receive` wrote.
        if unsafe { out.read() } != 0 {
            return abi::status::OK;
        }
        crate::park_as(Parked::Blocked);
        let status = deliver_to_self();
        if status != abi::status::OK {
            return status;
        }
    }
}

/// `alm.std.endChildren()` -- wait, in a task body's teardown, for everything it started.
///
/// [8.11] step 5: the deferred calls of the body procedure "run at once if the task has no
/// child that has not ended ... Otherwise they are held back, and run when the task becomes
/// closing, after its children have ended." Emitted by the backend immediately before the
/// deferred-call sequence of any procedure that has one, and a no-op in all but one case:
/// the frame has to be the task's outermost, which is what `depth == 1` says.
///
/// It is the only way the hold-back can be expressed at all. A body's deferred calls are
/// emitted inline at its `ret`, so nothing outside the body can run them later -- the wait
/// has to be *inside* the teardown, before they start.
///
/// It raises nothing. `Closed` at an interruption point would be raised in a task whose body
/// has already returned, and [8.11] ends such a task normally.
///
/// # Safety
/// Called from generated code with the ordinary convention and nothing to read or write.
#[unsafe(export_name = "alm.std.endChildren")]
pub unsafe extern "C" fn end_children(_out: *mut i64) -> i32 {
    if crate::task().depth != 1 {
        // Not the task's outermost frame: these are an ordinary procedure's deferred calls,
        // which [5.1] runs when that procedure exits and nothing holds back.
        return abi::status::OK;
    }
    // The body has returned, which is exactly what [8.1] calls finishing -- "A task
    // **finishes** when its body returns or an exception leaves it" -- and the mark has to
    // be set *here*, before the wait, not after the thread is done with the task. The
    // closure that cancels this task's descendants reads it ("if X is finished then every
    // descendant of X is cancelled" [8.11]), so a wait that began before the mark would be
    // a wait for children nothing had told to stop.
    crate::mark_finished();
    let slot = crate::own_slot();
    while !crate::children_have_ended(slot) || has_pending_children(slot) {
        crate::park();
    }
    abi::status::OK
}

/// Cancels requested in this round, waiting for step 7 [8.11].
///
/// "`cancel(h)` is requested during a round and applied at step 7 of the boundary (8.3)."
/// A list and not a flag per task, because a `cancel` happens while the program is running
/// and ADR-017 rule 1 keeps a running task out of another's state.
static CANCELS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// `cancel(h)` -- [8.11]: "ask the child to close. It takes effect at the next boundary."
///
/// # Safety
/// `handle` is a place of the caller's (abi §5).
#[unsafe(export_name = "alm.std.cancel")]
pub unsafe extern "C" fn cancel(_out: *mut i64, handle: *const i64) -> i32 {
    if crate::share::refused() {
        return abi::status::RAISED;
    }
    // Sound: a place of the caller's.
    let word = unsafe { handle.read() };
    if word == 0 {
        crate::raise(alm_core::Predefined::NilReference);
        return abi::status::RAISED;
    }
    let Some(slot) = slot_of_child(word) else {
        crate::raise(alm_core::Predefined::DeadTask);
        return abi::status::RAISED;
    };
    // "On a child that has ended it still applies to the child's holders" [8.10], so an
    // ended child is recorded like any other and the closure does the rest.
    CANCELS.lock().unwrap_or_else(|e| e.into_inner()).push(slot);
    abi::status::OK
}

/// Step 7 of the boundary [8.3], [8.11]: apply the round's cancels, close the marked set,
/// and decide which tasks become closing.
///
/// Three things in one step because [8.11] defines them as one: "`cancel(h)` is requested
/// during a round and applied at step 7 of the boundary (8.3). The closure then marks the
/// child, its holders and their descendants."
///
/// Becoming closing is here too, though [8.3] does not name a step for it. It cannot be
/// earlier: it asks whether every child and every holder has *ended*, which step 3 records.
/// It cannot be later either, because step 8 delivers the failures of tasks that ended and
/// a task that becomes closing this boundary has not. So it is the tail of step 7, after
/// the closure it depends on.
fn apply_cancels() {
    let requested = std::mem::take(&mut *CANCELS.lock().unwrap_or_else(|e| e.into_inner()));
    let table = crate::slots_at_boundary();
    for slot in requested {
        if let Some(entry) = table.get_mut(slot) {
            entry.status_mut().cancelled = true;
        }
    }
    // "An interrupt or terminate signal ... is applied at step 7 of the boundary at which
    // it takes effect, as a `cancel` of the initial task" [8.11]. Literally a cancel of
    // slot 0 and nothing else: the closure below marks the tree, the waves make each task
    // closing in turn, and `Closed` reaches every one of them at its next interruption
    // point. A signal has no path of its own through the shutdown, which is the point --
    // the one [8.11] describes is already here, and a second one would be a second order.
    if crate::signal::pending().is_some()
        && let Some(initial) = table.first_mut()
    {
        initial.status_mut().cancelled = true;
    }
    close_the_marked_set();
    become_closing();
}

/// "At every boundary, if X is cancelled then every holder of X and every descendant of X
/// is cancelled, and if X is finished then every descendant of X is cancelled. A cancelled
/// holder in turn cancels its own holders and descendants" [8.11].
///
/// A fixpoint, because "in turn": a task cancelled by the closure cancels its own holders,
/// which may cancel theirs. It terminates because the set of cancelled tasks only grows and
/// the registry is finite.
///
/// "A finished task does not cancel its holders, so they continue" -- which is the whole
/// difference between the two halves, and the reason the walk asks which of the two a task
/// is rather than only whether it is marked.
fn close_the_marked_set() {
    loop {
        let table = crate::slots_at_boundary();
        let mut added: Vec<usize> = Vec::new();
        for slot in 0..table.len() {
            let (cancelled, finished) = {
                let status = table[slot].status();
                (status.cancelled, status.finished)
            };
            if !(cancelled || finished) {
                continue;
            }
            // Descendants, in both halves of the rule. Walked from the children's side
            // because `parent` is what a task records; the alternative is a child list per
            // task, which would have to be kept in step with it.
            for (other, entry) in table.iter().enumerate() {
                if other != slot && entry.status().parent == slot && !entry.status().cancelled {
                    added.push(other);
                }
            }
            // Holders, only when cancelled.
            if cancelled {
                let holders = table[slot].status().holders.clone();
                for h in holders {
                    if table.get(h).is_some_and(|e| !e.status().cancelled) {
                        added.push(h);
                    }
                }
            }
        }
        if added.is_empty() {
            return;
        }
        let table = crate::slots_at_boundary();
        for slot in added {
            table[slot].status_mut().cancelled = true;
        }
    }
}

/// "A marked task becomes **closing** at the first boundary at which all its children have
/// ended and, if it is cancelled, all its holders have ended" [8.11].
///
/// "Everything that becomes closing at the same boundary does so together, a **wave**" --
/// which is what computing the whole set against the state as it stands, and only then
/// writing it, is for. A loop that marked each task as it found it would let a parent that
/// becomes closing in this wave count as "not ended" for one task and as closing for the
/// next, which is a difference in the round a deferred call runs in.
fn become_closing() {
    let table = crate::slots_at_boundary();
    let ended: Vec<bool> = table.iter().map(crate::Slot::has_ended).collect();
    let mut wave: Vec<usize> = Vec::new();
    for slot in 0..table.len() {
        let status = table[slot].status();
        if !status.marked() || status.closing || ended[slot] {
            continue;
        }
        let children_gone = (0..table.len())
            .filter(|&other| other != slot && table[other].status().parent == slot)
            .all(|other| ended[other]);
        let holders_gone = !status.cancelled
            || status
                .holders
                .iter()
                .all(|&h| ended.get(h).copied() == Some(true));
        if children_gone && holders_gone {
            wave.push(slot);
        }
    }
    let table = crate::slots_at_boundary();
    for slot in wave {
        table[slot].status_mut().closing = true;
        // The same fact in the task block, where generated code and the runtime's own
        // interruption points can see it without a registry scan (abi §2, bit 0).
        if let Some(state) = table[slot].state_mut() {
            state.set_closing();
        }
    }
}

/// The registry slot a handle names, for the operations of [8.10].
///
/// Unlike `slot_of_handle`, an *ended* task still answers: [8.10] asks `ended(h)` and
/// `failed(h)` precisely about one, and a cancel "on a child that has ended ... still
/// applies to the child's holders". What is refused is `nil` and a word whose generation
/// does not match -- a slot reused by a later task must not answer for the one before it.
fn slot_of_child(handle: i64) -> Option<usize> {
    if handle == 0 {
        return None;
    }
    let slot = (handle >> 32) as usize;
    let generation = handle & 0xffff_ffff;
    match crate::registry().get(slot) {
        Some(entry) => (entry.generation_is(generation)).then_some(slot),
        // Past the end: a slot this round's `spawn` reserved, whose task is certainly
        // neither ended nor closing.
        None => (slot < reserved_slots()).then_some(slot),
    }
}

/// The three questions [8.10] lets a parent ask about a child.
#[derive(Clone, Copy)]
enum Question {
    Ended,
    Closing,
    Failed,
}

/// `ended(h)`, `closing(h)`, `failed(h)` -- [8.10]: "as of the start of the round".
///
/// One body for the three because the only thing that differs is the field, and because
/// "as of the start of the round" is the part that has to be the same for all of them:
/// every field it reads is written at a boundary and nowhere else, so a running task's
/// thread reading them *is* reading the state the round began with. Nothing here has to
/// snapshot anything.
fn ask(out: *mut i64, handle: *const i64, question: Question) -> i32 {
    // Sound: places of the caller's (abi §5).
    let word = unsafe { handle.read() };
    if word == 0 {
        // [8.10]: "The zero value is `nil`, and using it raises `NilReference`."
        crate::raise(alm_core::Predefined::NilReference);
        return abi::status::RAISED;
    }
    let Some(slot) = slot_of_child(word) else {
        crate::raise(alm_core::Predefined::DeadTask);
        return abi::status::RAISED;
    };
    let answer = match crate::registry().get(slot) {
        Some(entry) => match question {
            Question::Ended => entry.has_ended(),
            Question::Closing => entry.status().closing,
            Question::Failed => entry.status().failed,
        },
        // A reservation: the task does not exist yet, so it has not ended, is not closing
        // and has not failed.
        None => false,
    };
    if matches!(question, Question::Failed) && answer {
        // "Observing a failure this way counts as delivery (8.6)" [8.10]. So a `failed(h)`
        // that answers true takes the failure out of the parent's pending slot, and the
        // program's status does not become 1 for a failure its parent asked about.
        observe_failure(slot);
    }
    // Sound: the caller's place for the `bool` result.
    unsafe { out.write(i64::from(answer)) };
    abi::status::OK
}

/// A failure the parent has now observed [8.6], [8.10].
///
/// Clears the pending slot *and* the program-wide undelivered flag's reason. The flag
/// itself is the failure slice's to get right; what matters here is that an observation
/// through `failed(h)` or `awaitEnd(h)` is one, as [8.10] says in as many words.
fn observe_failure(slot: usize) {
    let parent = crate::registry()
        .get(slot)
        .map_or(0, |entry| entry.status().parent);
    // "When `failed(h)` or `awaitEnd(h)` observes a failure that is pending, it ceases to be
    // pending" [8.6]. Only when it is *this* child's: a parent with two failed children has
    // one pending place, and asking about the one that did not get it must not throw away
    // the one that did.
    if let Some(entry) = crate::registry().get_mut(parent)
        && let Some(state) = entry.state_mut()
        && state.pending_failure_is(slot)
    {
        let _ = state.take_failure();
    }
    crate::settle_failure(slot);
}

#[unsafe(export_name = "alm.std.ended")]
pub unsafe extern "C" fn ended(out: *mut i64, handle: *const i64) -> i32 {
    // Sound: the caller's places (abi §5).
    ask(out, handle, Question::Ended)
}

#[unsafe(export_name = "alm.std.closing")]
pub unsafe extern "C" fn closing(out: *mut i64, handle: *const i64) -> i32 {
    // Sound: the caller's places (abi §5).
    ask(out, handle, Question::Closing)
}

#[unsafe(export_name = "alm.std.failed")]
pub unsafe extern "C" fn failed(out: *mut i64, handle: *const i64) -> i32 {
    // Sound: the caller's places (abi §5).
    ask(out, handle, Question::Failed)
}

/// `disown(h)` -- [8.10]: "the parent will not observe the child's failure".
///
/// "The failure is written to the report when it happens, is never pending, and does not
/// affect the exit status." Writing the report is the child's own doing at the moment it
/// fails, so what this has to undo is the other two -- and it may be called either before
/// the child fails or after, so it both sets the flag and clears what is already pending.
///
/// # Safety
/// `handle` is a place of the caller's (abi §5).
#[unsafe(export_name = "alm.std.disown")]
pub unsafe extern "C" fn disown(_out: *mut i64, handle: *const i64) -> i32 {
    if crate::share::refused() {
        return abi::status::RAISED;
    }
    // Sound: a place of the caller's.
    let word = unsafe { handle.read() };
    if word == 0 {
        crate::raise(alm_core::Predefined::NilReference);
        return abi::status::RAISED;
    }
    let Some(slot) = slot_of_child(word) else {
        crate::raise(alm_core::Predefined::DeadTask);
        return abi::status::RAISED;
    };
    match crate::registry().get_mut(slot) {
        Some(entry) => entry.status_mut().disowned = true,
        // A slot step 4 has not filled yet: the flag has nowhere to go until it has.
        None => disown_when_filled(slot),
    }
    // "is never pending": a failure that already arrived stops being pending now.
    observe_failure(slot);
    abi::status::OK
}

/// `awaitEnd(h)` -- [8.10]: "block until the child has ended. It raises the child's failure
/// if it failed and was not disowned (8.6). It is an interruption point".
///
/// A loop around the boundary, as `await` is, and it looks *before* it parks where `await`
/// looks after: a child that ended at an earlier boundary has already ended, and a wait for
/// it would be a wait for a boundary that has nothing to do with it.
///
/// Not done: `Closed` at this interruption point [8.11], and the grace backstop. A child
/// that never ends is waited for through empty rounds.
///
/// # Safety
/// `handle` is a place of the caller's (abi §5).
#[unsafe(export_name = "alm.std.awaitEnd")]
pub unsafe extern "C" fn await_end(_out: *mut i64, handle: *const i64) -> i32 {
    if crate::share::refused() {
        return abi::status::RAISED;
    }
    // Sound: a place of the caller's.
    let word = unsafe { handle.read() };
    if word == 0 {
        crate::raise(alm_core::Predefined::NilReference);
        return abi::status::RAISED;
    }
    let Some(slot) = slot_of_child(word) else {
        crate::raise(alm_core::Predefined::DeadTask);
        return abi::status::RAISED;
    };
    loop {
        // "At `await`, `awaitEnd` and `awaitChange` it is raised even if ... the child has
        // ended" [8.11].
        if crate::closing_here() {
            crate::raise(alm_core::Predefined::Closed);
            return abi::status::RAISED;
        }
        // [8.11]'s grace budget: "When it reaches `--grace-time`, the blocking call the
        // task is in raises `Timeout`, and so does every later blocking call it makes."
        // This is the call a clean-up blocks in -- `Closed` is suppressed there, so the
        // check above does not fire -- which is the whole case the budget exists for.
        if crate::grace_time_used_up() {
            crate::raise(alm_core::Predefined::Timeout);
            return abi::status::RAISED;
        }
        let entry = crate::registry().get(slot);
        if entry.is_some_and(crate::Slot::has_ended) {
            break;
        }
        crate::park_as(Parked::AwaitingEnd(slot));
        let status = deliver_to_self();
        if status != abi::status::OK {
            return status;
        }
    }
    let (failed, exception, disowned) = match crate::registry().get(slot) {
        Some(entry) => {
            let status = entry.status();
            (status.failed, status.exception, status.disowned)
        }
        None => (false, 0, false),
    };
    // "`awaitEnd(h)` on a disowned child returns normally" [8.10].
    if failed && !disowned {
        observe_failure(slot);
        crate::raise_indexed(exception);
        return abi::status::RAISED;
    }
    abi::status::OK
}

/// `awaitChange(v, seen)` -- [8.12]: "block until the version number is above `seen`, and
/// return it. It is an interruption point. If the owner has ended and there is nothing
/// newer, it raises `DeadTask`."
///
/// The order of the three answers is the spec's, and it is not the order the words are in:
/// a newer version is answered *even when the owner has already ended*, because "a reader
/// woken by the last publish sees that version, and its next `awaitChange` raises
/// `DeadTask`". Only a reader with nothing left to see is refused.
///
/// # Safety
/// `view` is a place holding a `view of R`, `seen` a place holding a `ref` to a `fixed`
/// version number, and `out` the place for the result.
#[unsafe(export_name = "alm.std.awaitChange")]
pub unsafe extern "C" fn await_change(
    out: *mut *mut u8,
    view: *const i64,
    seen: *const *const u8,
) -> i32 {
    if crate::in_share_initializer() {
        // "`newView`, `publish` and `awaitChange` raise `BadContext` in a `share`
        // initializer" [8.12].
        crate::raise(alm_core::Predefined::BadContext);
        return abi::status::RAISED;
    }
    // Sound: places of the caller's.
    let word = unsafe { view.read() };
    let since_object = unsafe { seen.read() };
    if word == 0 || since_object.is_null() {
        crate::raise(alm_core::Predefined::NilReference);
        return abi::status::RAISED;
    }
    // Sound: a live `fixed` object, as `dec::write` lays one out.
    // A `seen` too large for an `i64` is a number no view will ever reach, so the
    // reader waits for ever -- which is what the program asked for.
    let since = unsafe { crate::dec::read(since_object) }
        .to_i64()
        .unwrap_or(i64::MAX);
    loop {
        // "`Closed` wins over a changed version at `awaitChange` (8.11)" -- checked before
        // the view is looked at, which is what "wins over" means: a reader with a version
        // waiting still gets `Closed`.
        if crate::closing_here() {
            crate::raise(alm_core::Predefined::Closed);
            return abi::status::RAISED;
        }
        if crate::grace_time_used_up() {
            crate::raise(alm_core::Predefined::Timeout);
            return abi::status::RAISED;
        }
        match crate::view::change_since(word, since) {
            crate::view::Change::Now(n) => {
                let object = crate::dec::write(&alm_core::decimal::Decimal::from_i64(n));
                if object.is_null() {
                    return abi::status::RAISED;
                }
                // Sound: the caller's place for a reference.
                unsafe { out.write(object) };
                return abi::status::OK;
            }
            crate::view::Change::Dead => {
                crate::raise(alm_core::Predefined::DeadTask);
                return abi::status::RAISED;
            }
            crate::view::Change::NoSuchView => {
                crate::raise(alm_core::Predefined::NilReference);
                return abi::status::RAISED;
            }
            crate::view::Change::Wait => {}
        }
        crate::park_as(Parked::AwaitingChange(word, since));
        let status = deliver_to_self();
        if status != abi::status::OK {
            return status;
        }
    }
}

/// `replyTo(queue, n)` -- [8.2]: "returns a reply to the task's own inbox `queue` that
/// takes up to `n`".
///
/// # Safety
/// All three are places of the caller's (abi §5).
#[unsafe(export_name = "alm.std.replyTo")]
pub unsafe extern "C" fn reply_to(out: *mut i64, queue: *const i64, n: *const i64) -> i32 {
    if crate::share::refused() {
        return abi::status::RAISED;
    }
    // Sound: places of the caller's.
    let named = unsafe { queue.read() };
    let count = unsafe { n.read() };
    if named != crate::own_inbox() {
        // An `inbox` "can be used only by the task that owns it" [8.2], and the checker
        // stops a program from naming another task's, so this is the runtime's own check.
        crate::raise(alm_core::Predefined::NilReference);
        return abi::status::RAISED;
    }
    if count < 1 {
        // "`n` less than 1 raises `NegativeSize`" [8.2]. Zero as well as negative: a reply
        // that takes no answers is an address nothing can be sent to.
        crate::raise(alm_core::Predefined::NegativeSize);
        return abi::status::RAISED;
    }
    let Some(slot) = crate::slot_of_handle(named) else {
        crate::raise(alm_core::Predefined::DeadTask);
        return abi::status::RAISED;
    };
    let word = crate::message::make_reply(slot, count);
    // Sound: the caller's place for a one-word value.
    unsafe { out.write(word) };
    abi::status::OK
}

/// `answer(r, m)` -- [8.2]: "sends the message `m` to the task that made the reply, as
/// `send` does, and uses up one of the answers".
///
/// The same copy and the same queue as a `send`, and one extra refusal: "Once none are
/// left, an `answer` through any copy raises `DeadTask`, and so does an `answer` to a task
/// that has ended." The count is read here and *spent* at the boundary, which is not the
/// same check twice -- this one refuses an `answer` to a reply earlier rounds used up,
/// where the boundary settles the answers of one round against each other in an order that
/// does not exist until the round is over.
///
/// # Safety
/// `reply` is a place holding a `reply of R`, `root` a place holding a `ref R`, and `ty`
/// the descriptor of `R` (abi §13).
#[unsafe(export_name = "alm.std.answer")]
pub unsafe extern "C" fn answer(
    _out: *mut i64,
    reply: *const i64,
    root: *const *mut u8,
    ty: *const crate::TypeDesc,
) -> i32 {
    crate::jitter::perturb();
    if crate::share::refused() {
        return abi::status::RAISED;
    }
    // Sound: both are places of the caller's, as abi §5 lays one out.
    let word = unsafe { reply.read() };
    let payload = unsafe { root.read() };
    if word == 0 {
        // [8.2]: "The zero value is `nil`, and `answer` through it raises `NilReference`."
        crate::raise(alm_core::Predefined::NilReference);
        return abi::status::RAISED;
    }
    let Some((to, left)) = crate::message::reply_target(word) else {
        crate::raise(alm_core::Predefined::DeadTask);
        return abi::status::RAISED;
    };
    if !left {
        crate::raise(alm_core::Predefined::DeadTask);
        return abi::status::RAISED;
    }
    // "and so does an `answer` to a task that has ended". The requester, not the reply:
    // a cell outlives its task, and what is gone is the queue the answer would go to.
    if crate::task_has_ended(to) {
        crate::raise(alm_core::Predefined::DeadTask);
        return abi::status::RAISED;
    }
    // Sound: `payload` is a live object of this task's, or null, and a message type's graph
    // is a tree [8.2].
    let Some(copied) = (unsafe { crate::message::copy(payload, ty) }) else {
        crate::raise(alm_core::Predefined::OutOfMemory);
        return abi::status::RAISED;
    };
    // [8.4] prices `answer` beside `new` and `send`, at "the copy price of the objects
    // created or copied", charged after the walk for the reason a `send`'s is.
    let status = crate::alm_charge(copied.price());
    if status != abi::status::OK {
        crate::message::discard(copied);
        return status;
    }
    let state = crate::state();
    let order = state.sent;
    state.sent += 1;
    let from = state.block.number;
    crate::message::pend_through(to, from, order, copied, Some(word));
    abi::status::OK
}

/// Throw away the copies a `spawn` had already made when a later argument refused.
///
/// "If `spawn` raises an exception, nothing is moved" [8.1] -- and nothing is copied
/// either, as far as the program can tell. The copies exist, so they have to be freed:
/// they belong to no task's table yet, so nothing else would ever free them.
fn discard_arguments(values: Vec<Argument>) {
    for v in values {
        if let Argument::Graph(c) = v {
            crate::message::discard(c);
        }
    }
}

/// `self(queue)` -- [8.2]: "returns a `mailbox of R` for the task's own inbox".
///
/// The answer is the argument. An `inbox of R` already holds this task's handle word, and
/// a `mailbox of R` is a handle word too (abi §12.4): the two differ in what a *program*
/// may do with them, which is the checker's business, and not in what they name. What is
/// left for the runtime is the check -- an inbox "can be used only by the task that owns
/// it", and a word that is not this task's is a compiler bug worth hearing about.
///
/// # Safety
/// Both are places of the caller's (abi §5).
#[unsafe(export_name = "alm.std.self")]
pub unsafe extern "C" fn own_mailbox(out: *mut i64, queue: *const i64) -> i32 {
    if crate::share::refused() {
        return abi::status::RAISED;
    }
    // Sound: a place of the caller's, holding its own `inbox of R`.
    let word = unsafe { queue.read() };
    debug_assert_eq!(
        word,
        crate::own_inbox(),
        "`self` on an inbox that is not this task's, which [8.2] makes unwritable"
    );
    // Sound: the caller's place for a one-word value.
    unsafe { out.write(word) };
    abi::status::OK
}

/// `link(h)` -- [8.10]: "return a `mailbox of R` for the child's inbox, to be passed to
/// `spawn`".
///
/// Also the argument, for the reason `self` is. It is a separate entry point because the
/// two differ in everything around the word: [8.4] prices this one at a step, the argument
/// is a handle a program can hold after its task has ended, and the holder graph the
/// handle slice will record is recorded at the `spawn` this feeds rather than here.
///
/// A handle to a task that has *ended* still answers a link. [8.10] gives `link` no
/// `DeadTask`, and [8.1] puts the refusal at the `spawn` instead -- "`spawn` raises
/// `DeadTask` if a mailbox argument names a task that is marked or has ended, judged by
/// the state at the start of the round" -- which is the only place that can judge it
/// against a round.
///
/// # Safety
/// Both are places of the caller's (abi §5).
#[unsafe(export_name = "alm.std.link")]
pub unsafe extern "C" fn link(out: *mut i64, handle: *const i64) -> i32 {
    if crate::share::refused() {
        return abi::status::RAISED;
    }
    // Sound: a place of the caller's, holding a `task of R`.
    let word = unsafe { handle.read() };
    if word == 0 {
        // [8.10]: "The zero value is `nil`, and using it raises `NilReference`."
        crate::raise(alm_core::Predefined::NilReference);
        return abi::status::RAISED;
    }
    // Sound: the caller's place for a one-word value.
    unsafe { out.write(word) };
    abi::status::OK
}

/// `spawn(body, args...)` -- [8.1]: "starts a task running `body` and returns a handle to
/// it", and binds its parameters.
///
/// One entry point for both forms. A `spawn` with no arguments was an ordinary library
/// call until the arguments arrived, and keeping two would mean two conventions for one
/// call: this one's flag and count are immediates, where abi §5 passes every Alúma
/// parameter as a pointer to a place, so they cannot share a declaration.
///
/// The copies happen here, at the call, because [8.2] copies "the objects reachable from
/// `m` at the moment of the call": a copy deferred to the boundary would see whatever the
/// creator did to the graph in the rest of the round. They are adopted at step 4, where
/// the task whose heap they belong to exists.
///
/// # Safety
/// `body` is the code address of the task thunk (abi §12.4), `out` the caller's place for
/// the handle, and `args` points at `argc` entries of which the first `inbox` are not read.
#[unsafe(export_name = "alm.std.spawn")]
pub unsafe extern "C" fn spawn(
    out: *mut i64,
    body: *const (),
    inbox: i64,
    argc: i64,
    args: *const SpawnArg,
) -> i32 {
    crate::jitter::perturb();
    if crate::share::refused() {
        return abi::status::RAISED;
    }
    // "New work stops in a marked task. `spawn` raises `Closed`" [8.11]. An ordinary
    // exception at this call and not a pending state: "it can be caught, it is not
    // repeated, and if it leaves the body the task finishes normally" -- so it is raised
    // here rather than through `deliver_to_self`, and a *marked* task raises it where only
    // a *closing* one raises at an interruption point. This is what makes the termination
    // argument work: "A marked task can start no task and receive no new holder."
    if crate::marked_here() {
        crate::raise(alm_core::Predefined::Closed);
        return abi::status::RAISED;
    }
    // Sound: the address of a thunk the artifact defines, which has this shape by
    // construction (abi §12.4).
    let shape = unsafe { std::mem::transmute::<*const (), Body>(body) };
    let flag = inbox != 0;
    // Word 0 is the task's own inbox when it has one, and nothing here knows its handle:
    // step 4 fills it. The remaining entries are the arguments, in declaration order.
    let first = usize::from(flag);
    let count = usize::try_from(argc).unwrap_or(0);
    let mut values = Vec::with_capacity(count.saturating_sub(first));
    let mut price = 0i64;
    for k in first..count {
        // Sound: `args` points at `argc` entries, which the backend both sized and filled.
        let a = unsafe { args.add(k).read() };
        if a.kind == abi::spawn::WORD {
            values.push(Argument::Word(a.word));
            continue;
        }
        if a.kind == abi::spawn::VIEW {
            // [8.12] clause (d): the new task will be able to reach this view, so it joins
            // the set the last version is charged to. Recorded at step 4 rather than here,
            // for the reason a `mailbox` holder is: a slot is a task only once step 4 has
            // filled it.
            values.push(Argument::View(a.word));
            continue;
        }
        if a.kind == abi::spawn::MOVED {
            // "A `File`, `Listener` or `publisher` argument must be a variable. It is
            // **moved**: the variable becomes `nil` when the call succeeds" [8.1]. The
            // third field of the row is the place, not a descriptor (abi §12.4).
            values.push(Argument::Moved {
                word: a.word,
                place: a.ty as *mut i64,
            });
            continue;
        }
        if a.kind == abi::spawn::MAILBOX {
            if a.word == 0 {
                // [8.2]: "The zero value is `nil`, and sending to it raises
                // `NilReference`." A `spawn` given one would make the new task a holder of
                // nothing, and the refusal belongs at the call that can still be stopped.
                discard_arguments(values);
                crate::raise(alm_core::Predefined::NilReference);
                return abi::status::RAISED;
            }
            // "`spawn` raises `DeadTask` if a mailbox argument names a task that is marked
            // or has ended, judged by the state at the start of the round" [8.10]. Judged
            // here and not at step 4 because that is what "at the start of the round"
            // means: both fields change only at a boundary, so the call reads the state the
            // round began with. "This is what stops new holders from appearing once a task
            // is closing."
            let Some(held) = crate::slot_of_handle(a.word).filter(|s| !crate::task_is_marked(*s))
            else {
                discard_arguments(values);
                crate::raise(alm_core::Predefined::DeadTask);
                return abi::status::RAISED;
            };
            values.push(Argument::Link { word: a.word, held });
            continue;
        }
        // Sound: a non-null descriptor marks a `ref R` argument, whose word is a live
        // object of this task's or null, and whose graph is a tree [8.2].
        let payload = a.word as *mut u8;
        let Some(copied) = (unsafe { crate::message::copy(payload, a.ty) }) else {
            discard_arguments(values);
            crate::raise(alm_core::Predefined::OutOfMemory);
            return abi::status::RAISED;
        };
        price = price.saturating_add(copied.price());
        values.push(Argument::Graph(copied));
    }
    // [8.4] prices a `spawn` at "1 plus the copy price of the copied arguments". The 1 is
    // charged at the call site, where the count is known; this is the other half, charged
    // after the walk for the reason a `send`'s is.
    if price > 0 {
        let status = crate::alm_charge(price);
        if status != abi::status::OK {
            discard_arguments(values);
            return status;
        }
    }
    // "The variable becomes `nil` when the call succeeds", so the clearing is here: past
    // every refusal above and before the handle is written. [8.1] also says "a `spawn` that
    // raises moves nothing", which is what putting it after them means.
    for v in &values {
        if let Argument::Moved { place, .. } = v {
            // Sound: a place of the caller's for a one-word value, which the backend filled
            // from `place_ptr` (abi §12.4).
            unsafe { place.write(0) };
        }
    }
    let handle = create(shape, flag, values);
    // Sound: `out` is the caller's place for a `task`, a one-word value (abi §12.4).
    unsafe { out.write(handle) };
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

    /// A body that does nothing, for the tests below: they are about the numbering, and a
    /// body that ran would need a thread and a round to run in.
    unsafe extern "C" fn nothing(_out: *mut i64, _words: *const i64) -> i32 {
        abi::status::OK
    }

    /// Sort a made-up round's worth of creations the way step 4 does, and read off the
    /// numbers. The ordering is the whole rule, so it is tested without the registry, the
    /// threads or the limits in the way.
    fn numbering(created: &[(i64, u64)]) -> Vec<(i64, u64)> {
        let mut pending: Vec<Pending> = created
            .iter()
            .map(|(creator, order)| Pending {
                slot: 0,
                creator: *creator,
                order: *order,
                creator_slot: 0,
                body: nothing,
                inbox: false,
                args: Vec::new(),
            })
            .collect();
        pending.sort_by_key(|p| (p.creator, p.order));
        pending.iter().map(|p| (p.creator, p.order)).collect()
    }

    /// [8.1]: "ordered by the creator's number and then by creation order".
    ///
    /// Given in the order the threads might have reached the queue, which is the order the
    /// rule exists to discard: task 3 spawning first does not get the lower number.
    #[test]
    fn new_tasks_are_numbered_by_creator_then_creation_order() {
        let arrived = [(3, 0), (1, 1), (3, 1), (1, 0), (2, 0)];
        assert_eq!(
            numbering(&arrived),
            vec![(1, 0), (1, 1), (2, 0), (3, 0), (3, 1)],
            "[8.1]: the creator's number first, then that creator's own creation order"
        );
    }

    /// The same round's creations in a different arrival order give the same numbering.
    ///
    /// This is [8.7.2] applied to [8.1]: "the outcome does not depend on which task ran
    /// first". A sort by arrival, or a single global creation counter, passes the test
    /// above and fails this one.
    #[test]
    fn the_numbering_does_not_depend_on_which_task_spawned_first() {
        let one = [(3, 0), (1, 1), (3, 1), (1, 0), (2, 0)];
        let other = [(1, 0), (2, 0), (3, 0), (1, 1), (3, 1)];
        assert_eq!(
            numbering(&one),
            numbering(&other),
            "two arrival orders of one round's creations, one numbering"
        );
    }

    /// A handle is a slot and a generation in one word, as abi §12.4 packs it.
    ///
    /// Never zero for a real task, which is what lets `nil` be the zero value [8.10]
    /// without a tag beside it: the generation counts from 1, so even slot 0 -- the initial
    /// task, which is nobody's child -- would give a non-zero word.
    #[test]
    fn a_handle_is_never_the_nil_word() {
        for slot in [0usize, 1, 7, 4095] {
            let word = handle_word(slot, 1);
            assert_ne!(word, 0, "slot {slot} generation 1 is not `nil`");
            assert_eq!(word >> 32, slot as i64, "the slot reads back");
            assert_eq!(word & 0xffff_ffff, 1, "and so does the generation");
        }
    }
}
