//! `almrt`: the runtime compiled programs link against.
//!
//! `documentation/abi.md` is normative for every layout and every symbol here, and
//! `alm_core::abi` is its machine-readable half — this crate reads the offsets from
//! there rather than restating them, so a change to the ABI cannot be half-applied.
//!
//! Phase 4 is the **sequential** runtime: one task, numbered rounds, no scheduler. The task
//! block, the frame list, the step balance and the object table are all shaped for what
//! comes later, but nothing here parks for anyone else's sake.
//!
//! Unsafe is unavoidable: this is the code that owns the representation compiled code
//! addresses by offset. Each block says which part of `abi.md` makes it sound.

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::cell::UnsafeCell;
#[cfg(not(test))]
use std::io::Write;

use alm_core::abi;

mod dec;
pub mod file;
mod jitter;
mod message;
mod report;
mod sched;
mod share;
mod signal;
mod stdlib;
mod text;
mod time;
mod view;

/// The task block of `abi.md` §2.
#[repr(C)]
pub struct Task {
    pub steps: i64,
    pub frames: *mut u8,
    pub live: i64,
    pub limit: i64,
    pub depth: i64,
    pub number: i64,
    pub flags: i64,
    pub inflight: i32,
    pad: i32,
}

// The offsets compiled code uses are `abi::task`'s. If these disagree, every load in
// every generated program reads the wrong field, so they are checked at compile time
// rather than tested.
const _: () = {
    assert!(size_of::<Task>() as u64 == abi::task::SIZE);
    assert!(std::mem::offset_of!(Task, steps) as u64 == abi::task::STEPS);
    assert!(std::mem::offset_of!(Task, frames) as u64 == abi::task::FRAMES);
    assert!(std::mem::offset_of!(Task, live) as u64 == abi::task::LIVE);
    assert!(std::mem::offset_of!(Task, limit) as u64 == abi::task::LIMIT);
    assert!(std::mem::offset_of!(Task, depth) as u64 == abi::task::DEPTH);
    assert!(std::mem::offset_of!(Task, number) as u64 == abi::task::NUMBER);
    assert!(std::mem::offset_of!(Task, flags) as u64 == abi::task::FLAGS);
    assert!(std::mem::offset_of!(Task, inflight) as u64 == abi::task::INFLIGHT);
};

/// A procedure descriptor, `abi.md` §4. Read, never written.
#[repr(C)]
pub struct Desc {
    pub module: *const u8,
    pub name: *const u8,
    pub words: i32,
    pub slots: i32,
    pub slot_map: *const SlotEntry,
    pub sites: *const *const u8,
}

/// One row of a slot map, `abi.md` §4.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SlotEntry {
    pub word: i32,
    pub kind: i32,
}

/// A frame header, `abi.md` §3. The slot words follow it.
#[repr(C)]
pub struct Frame {
    pub prev: *mut Frame,
    pub desc: *const Desc,
    pub site: i32,
    pad: i32,
}

const _: () = {
    assert!(std::mem::offset_of!(Frame, prev) as u64 == abi::frame::PREV);
    assert!(std::mem::offset_of!(Frame, desc) as u64 == abi::frame::DESC);
    assert!(std::mem::offset_of!(Frame, site) as u64 == abi::frame::SITE);
    assert!(size_of::<Frame>() as u64 == abi::frame::WORDS);
};

/// A type descriptor, `abi.md` §13.
#[repr(C)]
pub struct TypeDesc {
    /// 0 holds no references, 1 a record with some, 2 an array whose elements have some.
    pub kind: i32,
    /// Bytes one element of a `ref array` occupies; 0 for a record.
    pub element_bytes: i32,
    /// What [8.4] prices the whole object at, for a record, where it is a constant. 0
    /// for an array, where it depends on the length.
    pub units: i32,
    pub count: i32,
    pub members: *const Member,
}

/// One row of a record descriptor's member table, `abi.md` §13.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Member {
    pub word: i32,
    /// `abi::SlotKind`, the same numbering a frame slot uses — and for the same reason:
    /// releasing a borrow frees an object its owner still holds.
    pub kind: i32,
    pub ty: *const TypeDesc,
}

// The options section and the entry wrapper, which `almbe` emits into every program
// (`abi.md` §9, §10).
// Both symbols come from the compiled program, so neither exists when `almrt` is built
// on its own as a test binary.
#[cfg(not(test))]
unsafe extern "C" {
    #[link_name = "alm_options"]
    static ALM_OPTIONS: [i64; abi::options::FIELDS.len()];
    /// The declared exceptions' qualified names, for the report (`abi.md` §6.1).
    ///
    /// Zero-length because the real length is the program's: what is wanted is the
    /// symbol's *address*, and a static of pointer type would instead read the first
    /// pointer in the array and treat that as the base.
    #[link_name = "alm_exceptions"]
    pub(crate) static ALM_EXCEPTIONS: [*const u8; 0];
    /// How many names `ALM_EXCEPTIONS` holds. Declared separately because a program that
    /// declares none emits the count and no array.
    #[link_name = "alm_exception_count"]
    pub(crate) static ALM_EXCEPTION_COUNT: i64;
    /// The program's `start`, in one signature whatever form [9.1] gave it (§10).
    #[link_name = "alm_start"]
    safe fn alm_start(code: *mut i64) -> i32;
    /// Runs every `share` initializer, in [4.2]'s order, before round 1. `almbe` emits
    /// it into every program -- including one with no `share`, where it returns 0 at once
    /// -- because only the backend knows the initializers' symbols (abi §10).
    #[link_name = "alm_shares"]
    safe fn alm_shares() -> i32;
}

/// Read one option by its index in `abi::options::FIELDS`.
#[cfg(not(test))]
fn option(field: &str) -> i64 {
    let index = abi::options::FIELDS
        .iter()
        .position(|f| *f == field)
        .expect("a field of the options section");
    // Sound: the section is a constant of exactly this shape, emitted by `almbe` into
    // the same program, and `index` is in range by construction.
    unsafe { ALM_OPTIONS[index] }
}

/// In a test binary there is no compiled program and so no options section, so the
/// defaults [8.9] states are used — the same values `almbe` would have baked in for a
/// program compiled with no switches. The tests that need a *different* limit set it on
/// the task block themselves, which is what `alm_init` would have done.
#[cfg(test)]
fn option(field: &str) -> i64 {
    let index = abi::options::FIELDS
        .iter()
        .position(|f| *f == field)
        .expect("a field of the options section");
    abi::options::values(&alm_core::options::Options::default())[index] as i64
}

// -- The task ------------------------------------------------------------------

/// Everything one task owns (ADR-017).
///
/// [8.1] gives every task "its own heap and call stack", [9.3] gives it its own files,
/// and ir §6.3 gives it the report record of the exception in flight. Each of those was a
/// `static` while there was one thread; here they are fields of one structure, one per
/// task, owned by the registry below.
///
/// **Not** owned by the thread. The ten steps of a boundary [8.3] are a single-threaded
/// phase that reads and writes the state of tasks other than the one running them — it
/// writes their buffered output in task-number order, discards the queues of tasks that
/// ended, appends messages to *receivers'* queues and handles the failures of tasks that
/// have ended — and a task that has ended has no thread left to ask. ADR-017 has the
/// whole argument.
pub struct TaskState {
    /// The block of abi §2, which compiled code reads and writes by offset through the
    /// pointer `alm_task` hands it.
    block: Task,
    /// The object table and its free list (abi §11): this task's heap.
    objects: Vec<Entry>,
    free: Vec<usize>,
    /// The file table of abi §12.3, and the counter that orders it.
    files: Vec<file::Entry>,
    opened: u64,
    /// The report record captured at the raise (ir §6.3).
    report: Option<report::Record>,
    /// The one failure of a child waiting to be delivered to this task [8.6].
    ///
    /// One slot and not a queue: [8.6] gives a task a "single pending-failure slot", and
    /// "if more than one child has failed, the one with the lowest number is kept". A
    /// second failure is therefore not lost by accident -- it is dropped by the rule.
    failure: Option<Failure>,
    /// Has this task's body returned? [8.1]: "A task **finishes** when its body returns
    /// or an exception leaves it."
    finished: bool,
    /// An exception this task is owed at its next delivery point [8.2].
    ///
    /// Its own, unlike `failure`: a message of its own that did not fit the receiver's
    /// limit. One slot, because a second `OutOfMemory` owed to a task that has not yet
    /// reached a `sync` says nothing the first did not.
    owed: Option<i64>,
    /// Messages this task may receive [8.2]. Appended to only at a boundary, so
    /// everything in it is already receivable.
    queue: message::Queue,
    /// How many messages this task has sent this round, which is [8.3] step 5's "send
    /// order". Per sender for the reason `spawned` is per creator.
    sent: u64,
    /// How many tasks this one has created, which is [8.1]'s "creation order".
    ///
    /// Per creator and not program-wide: [8.1] orders new tasks "by the creator's number
    /// and then by creation order", and a global counter would record the order the
    /// threads reached it in, which is exactly the thing that ordering exists to remove.
    spawned: u64,
    /// Why this task is parked, as it told the gate [8.3].
    ///
    /// Written by the task's own thread while it holds the gate's lock and read by the
    /// thread running the steps, so the mutex orders the two. [8.11]'s grace counter is
    /// the reason it is recorded at all: the counter "advances at each boundary at which
    /// the task is closing and ran in the round. A task that is idle repaying a budget
    /// debt is not counted", and `Repaying` is how a task says it did not run.
    parked: sched::Parked,
    /// [8.11]'s grace counter: boundaries at which this task was closing and had run.
    grace: i64,
    /// [8.11]'s grace budget: milliseconds spent blocked while closing.
    ///
    /// Wall-clock, which makes it the one quantity in the language that is not a count of
    /// something the program did. [8.11] means it that way -- "the time the task spends
    /// blocked while closing, for any reason, in milliseconds" -- because what it bounds is
    /// a wait on the outside world, which no number of rounds measures.
    grace_blocked: i64,
    /// Has the grace budget been used up? Sticky [8.11]: once it has, "the blocking call
    /// the task is in raises `Timeout`, and so does every later blocking call it makes".
    grace_timed_out: bool,
    /// This task's random stream [9.6], seeded from the run's seed and the task number on
    /// the first draw (ADR-012).
    ///
    /// Lazy because the number is not known when the state is made: [8.1] assigns numbers
    /// "at the boundary at the end of the round in which tasks are created", and the state
    /// exists from the `spawn` that asked for the task. A task that never draws never
    /// seeds, which costs nothing and keeps the stream a function of the number alone.
    pub(crate) rng: Option<u64>,
    /// Which thread may touch this between boundaries (ADR-017, rule 1), checked in debug
    /// builds. `None` before the task's thread starts and after it ends, when only the
    /// boundary phase reaches it.
    #[cfg(debug_assertions)]
    owner: Option<std::thread::ThreadId>,
}

/// A child's failure, waiting for its parent to observe it [8.6].
#[derive(Clone, Copy)]
pub(crate) struct Failure {
    /// The child's slot, so that raising this marks *that* failure delivered [8.6].
    pub(crate) slot: usize,
    /// The child's number, which is what decides between two of them.
    pub(crate) number: i64,
    /// The exception, as an index into the artifact's exception table (ir §6).
    pub(crate) exception: i64,
}

impl TaskState {
    /// This task's number [8.1], as its own thread reads it.
    ///
    /// `number_at_boundary` is the same field read by the thread crossing the boundary;
    /// two names because ADR-017's two rules are about who may read it when, and a name
    /// that said neither would make every call site a judgement.
    pub(crate) fn own_number(&self) -> i64 {
        self.block.number
    }

    /// Record a child's failure, keeping the lowest-numbered one [8.6].
    pub(crate) fn fail_child(&mut self, slot: usize, number: i64, exception: i64) -> bool {
        // "If the parent ... has no pending failure, the failure becomes the parent's
        // pending failure. If several children of one parent fail at the same boundary, the
        // lowest-numbered one takes that place. Any other failure is not raised" [8.6]. The
        // answer says whether this one took the place, because a failure that did not is
        // one nobody will raise, and [8.6] then makes it undelivered.
        match self.failure {
            Some(held) if held.number <= number => false,
            _ => {
                self.failure = Some(Failure {
                    slot,
                    number,
                    exception,
                });
                true
            }
        }
    }

    /// Take the pending failure, if there is one. Observing it is delivery [8.6].
    pub(crate) fn take_failure(&mut self) -> Option<Failure> {
        self.failure.take()
    }

    /// Is this failure the one pending here? For `failed(h)` and `awaitEnd(h)`, which
    /// "cease" a pending failure only when it is the one they are about [8.6].
    pub(crate) fn pending_failure_is(&self, slot: usize) -> bool {
        self.failure.is_some_and(|f| f.slot == slot)
    }

    /// Is something already waiting to be raised here? For [8.6]'s `Deadlock`.
    ///
    /// A task with an owed exception or a pending child failure is not waiting for anything
    /// that will never come: `deliver_to_self` hands it over the moment the task wakes.
    pub(crate) fn is_owed_something(&self) -> bool {
        self.owed.is_some() || self.failure.is_some()
    }

    /// Take the exception this task is owed, if any [8.2].
    pub(crate) fn take_owed(&mut self) -> Option<i64> {
        self.owed.take()
    }

    /// The closing wave reached this task [8.11] (abi §2, bit 0).
    pub(crate) fn set_closing(&mut self) {
        self.block.flags |= abi::task::FLAG_CLOSING as i64;
    }

    /// A fresh task, numbered `number`, with nothing allocated and no files open.
    ///
    /// The per-task limits of [8.9] are set *here* and not when a thread picks the task up.
    /// Step 4 numbers a task and step 5 appends messages to it in the same boundary, before
    /// any thread of its own has run, and [8.5] charges a queued message against "the
    /// receiving task's memory limit" -- which with a limit of zero refuses every message
    /// ever sent to a task in the round it was spawned in.
    fn new(number: i64) -> Box<Self> {
        let mut flags = 0;
        if option("strict_steps") != 0 {
            flags |= abi::task::FLAG_STRICT_STEPS as i64;
        }
        Box::new(Self {
            block: Task {
                steps: option("steps"),
                frames: std::ptr::null_mut(),
                live: 0,
                limit: option("memory"),
                depth: 0,
                number,
                flags,
                inflight: -1,
                pad: 0,
            },
            objects: Vec::new(),
            free: Vec::new(),
            files: Vec::new(),
            opened: 0,
            report: None,
            failure: None,
            finished: false,
            owed: None,
            queue: message::Queue::new(),
            sent: 0,
            spawned: 0,
            parked: sched::Parked::Yielded,
            grace: 0,
            grace_blocked: 0,
            grace_timed_out: false,
            rng: None,
            #[cfg(debug_assertions)]
            owner: None,
        })
    }
}

/// Every task's state, in task-number order from index 0 (the initial task, number 1).
///
/// `Box<TaskState>` and not `TaskState`: the registry grows when tasks are numbered, and
/// a `Vec<TaskState>` would move every element to do it, while abi §2 lets compiled code
/// keep the pointer `alm_task` gave it. ADR-017, rule 3.
///
/// The `Sync` is the access discipline of ADR-017 and not an absence of sharing: between
/// boundaries a task reaches only its own entry, and at a boundary every task is parked
/// and one thread reaches all of them. Rule 3 is what makes the two safe together — the
/// vector grows only while everything is parked.
/// One slot of the registry: a task's state while it has one, and the generation that
/// tells a handle to it apart from a handle to whatever takes the slot next.
///
/// The generation outlives the state for the reason a file's does (abi §12.3): [8.10]
/// makes `ended(h)` and `failed(h)` answerable about a child that has ended, and a task
/// that has ended has had its heap released ([8.1]: "Its heap is released at the end of
/// the round in which it ends"). So the answer cannot live in the state, and a bare index
/// would have a reused slot answer for the task that used to be in it.
pub(crate) struct Slot {
    generation: i64,
    /// Has the task that held this slot ended? [8.10], [8.2].
    ///
    /// Kept apart from "the slot holds no state", which it is not the same as. A slot with
    /// no state in it is *also* one a `spawn` has reserved and step 4 has not filled yet,
    /// and a task that does not exist yet is emphatically not one that has ended: [8.2]
    /// makes sending to a task "that has not ended" succeed, and a `send` in the same
    /// round as the `spawn` is the ordinary case. Inferring one from the other made every
    /// such `send` raise `DeadTask`.
    ended: bool,
    /// Everything about this task that has to outlive it [8.10], [8.11].
    ///
    /// In the slot and not in `TaskState`, for the reason `ended` is: [8.10] makes
    /// `ended(h)` and `failed(h)` answerable about a child that has ended, [8.11] keeps
    /// applying a cancel "on a child that has ended ... to the child's holders", and [8.1]
    /// releases a task's heap at the end of the round in which it ends. A field of the
    /// state would be gone exactly when the questions start being asked.
    status: Status,
    // `vec_box` says the `Box` is unnecessary because a `Vec` is already on the heap. It
    // is necessary for the opposite reason: a `Vec<TaskState>` keeps its elements *in*
    // that one allocation and moves every one of them when it grows, and abi §2 lets
    // compiled code keep the task-block pointer `alm_task` gave it. The indirection is
    // what makes the address stable while the registry grows (ADR-017, rule 3).
    state: Option<Box<TaskState>>,
}

struct Registry(UnsafeCell<Vec<Slot>>);
unsafe impl Sync for Registry {}
static TASKS: Registry = Registry(UnsafeCell::new(Vec::new()));

#[allow(clippy::mut_from_ref)]
fn registry() -> &'static mut Vec<Slot> {
    unsafe { &mut *TASKS.0.get() }
}

/// The registry, for the ten steps of a boundary — slots and all, which is what step 4
/// needs: it is the step that fills reserved slots in, and a reservation is a slot with
/// no state in it yet.
pub(crate) fn slots_at_boundary() -> &'static mut Vec<Slot> {
    debug_assert!(
        sched::crossing(),
        "the registry is reached outside the boundary phase (ADR-017 rule 2)"
    );
    registry()
}

/// A failure has been delivered or observed [8.6]: it will not set the exit status.
pub(crate) fn settle_failure(slot: usize) {
    if let Some(entry) = registry().get_mut(slot) {
        entry.status_mut().settled = true;
    }
}

/// Is any failure undelivered? [8.6]
///
/// "A failure is undelivered if it was not raised in the parent and the parent did not
/// observe it with `failed(h)` or `awaitEnd(h)`. A disowned child's failure is exempt."
/// Asked of every failed task, not of one program-wide flag: a program can deliver one
/// child's failure and never look at another's, and the second sets the exit status whatever
/// happened to the first. The flag recorded only the *last* answer, so a later observation
/// cleared an earlier failure nobody had seen.
///
/// Read from `main` once every other thread has left the party, which is the one moment the
/// registry is quiet without a boundary to make it so.
#[cfg_attr(test, allow(dead_code))]
fn any_failure_undelivered() -> bool {
    registry().iter().any(|entry| {
        let status = entry.status();
        status.failed && !status.settled && !status.disowned
    })
}

impl Slot {
    /// The state in this slot, if the slot holds one.
    pub(crate) fn state_mut(&mut self) -> Option<&mut TaskState> {
        self.state.as_deref_mut()
    }

    /// Take the state out, leaving the slot empty and its generation where it was.
    ///
    /// What happens to a task that is over a limit [8.1] and, later, to one whose heap is
    /// released when it ends. The generation stays so that a handle to it still answers.
    pub(crate) fn empty(&mut self) {
        self.state = None;
    }

    /// An empty slot: reserved by a `spawn`, not yet filled by step 4.
    pub(crate) fn reserved() -> Self {
        Self {
            generation: 0,
            ended: false,
            status: Status::default(),
            state: None,
        }
    }

    pub(crate) fn status(&self) -> &Status {
        &self.status
    }

    pub(crate) fn status_mut(&mut self) -> &mut Status {
        &mut self.status
    }

    /// Record that this slot's task has ended. Step 3 of the boundary [8.3].
    pub(crate) fn end(&mut self) {
        self.ended = true;
    }

    pub(crate) fn has_ended(&self) -> bool {
        self.ended
    }

    /// Does a handle's generation name *this* filling of the slot?
    ///
    /// A reserved slot has generation 0 and the handle names 1, which the `spawn` promised
    /// on step 4's behalf -- the same pair `slot_of_handle` accepts, and for the same
    /// reason: a handle is returned before the slot is filled.
    pub(crate) fn generation_is(&self, generation: i64) -> bool {
        self.generation == generation || (self.generation == 0 && generation == 1)
    }

    /// Put a numbered task in this slot and give it the next generation.
    ///
    /// The generation counts from 1 so that a handle word is never zero, which is what
    /// lets `nil` be the zero value [8.10] without a separate tag.
    pub(crate) fn fill(&mut self, state: Box<TaskState>) -> i64 {
        self.generation += 1;
        self.state = Some(state);
        self.generation
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.state.is_none()
    }
}

/// What a handle can be asked about a task, alive or not [8.10], [8.11].
///
/// Every field here answers a question [8.10] puts in the hands of the *parent*, which is
/// why none of them lives in the task: the parent asks after the child has ended, and the
/// answers have to still be there.
#[derive(Default)]
pub(crate) struct Status {
    /// The registry slot of the task that spawned this one. The initial task's parent is
    /// "the runtime" [8.1], recorded as slot 0 -- which is also the initial task's own
    /// slot, so the one task whose parent is itself is the one with no parent.
    pub(crate) parent: usize,
    /// "A task is **cancelled** if a `cancel` covers it" [8.11]: either `cancel(h)` named
    /// it, or the closure reached it from a cancelled or finished task.
    pub(crate) cancelled: bool,
    /// "A task is **finished** when its body has returned or an exception has left it, and
    /// it has not yet ended" [8.11]. Kept after it ends as well, because the closure asks
    /// about a task that has ended -- what it stops being is *marked*, not finished.
    pub(crate) finished: bool,
    /// This task's number [8.1], kept beside its slot.
    ///
    /// The state holds it too, but the state is gone once a task that never ran is emptied
    /// and step 8 still has to name it: [8.6]'s rule between two failures at one boundary is
    /// "the lowest-numbered one", and the report names the task.
    pub(crate) number: i64,
    /// Has this task's failure been delivered or observed? [8.6]
    ///
    /// "A failure is undelivered if it was not raised in the parent and the parent did not
    /// observe it with `failed(h)` or `awaitEnd(h)`." Per failure and not one flag for the
    /// program, because the question is asked of each one separately: a program can deliver
    /// one child's failure and never look at another's, and [8.6] makes the second set the
    /// exit status whatever happened to the first.
    ///
    /// A disowned child is exempt, which is recorded by settling it when the `disown`
    /// happens rather than by asking twice.
    pub(crate) settled: bool,
    /// Has step 8 handled this failure yet? Written once, so that a task that stays in the
    /// registry after it ended is not reported again at every later boundary.
    pub(crate) handled: bool,
    /// Stopped by [8.11]'s backstop, which is not the same as having ended on its own.
    ///
    /// Its thread is still alive -- a thread cannot be unwound from outside through
    /// `nounwind` generated frames, and an exception would run the deferred calls the
    /// backstop exists to skip -- so the stop is a `park` that never returns. The flag is
    /// what the thread reads to know that.
    pub(crate) stopped: bool,
    /// The body *and its deferred calls* have run: the task is ready for step 3 to end it.
    ///
    /// Not the same as `finished`, and the difference is the whole of [8.11] step 6: "A task
    /// ends when its deferred calls have run." A task is finished the moment its body
    /// returns, which is when the closure starts cancelling its descendants; it is ready to
    /// end only once the clean-up that waited for those descendants has itself run. Ending
    /// on `finished` alone has `awaitEnd(h)` answer before the parent's clean-up.
    pub(crate) returned: bool,
    /// "A marked task becomes **closing** at the first boundary at which all its children
    /// have ended and, if it is cancelled, all its holders have ended" [8.11].
    pub(crate) closing: bool,
    /// "true if the child ended by failure" [8.10]. Stays true after the failure has been
    /// observed: the question is what the task *did*, not what is still pending.
    pub(crate) failed: bool,
    /// The exception the task failed with, for whoever observes it [8.6].
    pub(crate) exception: i64,
    /// "the parent will not observe the child's failure" [8.10].
    pub(crate) disowned: bool,
    /// The tasks to which a link to *this* task was passed as a `spawn` argument [8.10].
    ///
    /// "The runtime records them when `spawn` is called." Not the tasks this one holds
    /// links to: the closure runs from a cancelled task to its holders, so this is the
    /// direction it is walked in.
    pub(crate) holders: Vec<usize>,
}

impl Status {
    /// "A task is **marked** if it is cancelled or finished" [8.11].
    pub(crate) fn marked(&self) -> bool {
        self.cancelled || self.finished
    }
}

/// Every task's state, for the ten steps of a boundary (ADR-017, rule 2).
///
/// Only callable while the boundary phase is running, which is the rule itself: between
/// boundaries a task reaches its own entry and nothing else, and at a boundary every task
/// is parked and one thread reaches all of them.
pub(crate) fn registry_at_boundary() -> impl Iterator<Item = &'static mut TaskState> {
    debug_assert!(
        sched::crossing(),
        "every task's state reached outside the boundary phase (ADR-017 rule 2)"
    );
    registry()
        .iter_mut()
        .filter_map(|slot| slot.state.as_deref_mut())
}

impl TaskState {
    /// This task's block, for the boundary phase. See `registry_at_boundary`.
    /// This task's open files, for step 1 of the boundary. Same discipline as
    /// [`Self::block_at_boundary`]: only the thread running the ten steps may call it.
    pub(crate) fn files_at_boundary(&mut self) -> &mut [file::Entry] {
        debug_assert!(
            sched::crossing(),
            "a task's files are reached from another thread only at a boundary (ADR-017)"
        );
        &mut self.files
    }

    pub(crate) fn block_at_boundary(&mut self) -> &mut Task {
        &mut self.block
    }

    /// This task's number, for the boundary phase. See `registry_at_boundary`.
    pub(crate) fn number_at_boundary(&mut self) -> i64 {
        self.block.number
    }

    /// This task's message queue, for step 5 of the boundary [8.3].
    pub(crate) fn queue_at_boundary(&mut self) -> &mut message::Queue {
        debug_assert!(
            sched::crossing(),
            "a task's queue is reached from another thread only at a boundary (ADR-017)"
        );
        &mut self.queue
    }

    /// Take a detached object into this task's heap, answering its handle (abi §11).
    ///
    /// The one way an object enters a heap other than through `alm_new`: a message's
    /// objects are allocated by the *sender* and belong to the receiver only once a
    /// boundary has put them here [8.2]. The entry is what makes it an ordinary object of
    /// this heap -- a `tap` of it resolves here, and `alm_release` frees it here.
    pub(crate) fn adopt_object(&mut self, base: *mut u8, bytes: usize, align: usize) -> usize {
        let payload = unsafe { base.add(PREFIX) };
        match self.free.pop() {
            Some(h) => {
                self.objects[h] = Entry {
                    payload,
                    // As in `alm_new`: the generation moved on at the release, so the
                    // entry already names one no live tap holds.
                    generation: self.objects[h].generation,
                    bytes,
                    align,
                };
                h
            }
            None => {
                self.objects.push(Entry {
                    payload,
                    generation: 1,
                    bytes,
                    align,
                });
                self.objects.len() - 1
            }
        }
    }
}

/// The registry slot a handle names, or `None` if its task has ended [8.2], [8.10].
///
/// A handle is `(slot << 32) | generation` (abi §12.4) and the generation is what makes
/// the answer honest: a slot is reused, so a handle to a task that has ended must not be
/// answered by whatever is in its slot now. [8.2]: "Sending to a task that ended in an
/// earlier round raises `DeadTask`."
///
/// The **slot** and not the task's number, because a `send` in the round the task was
/// spawned in has no number to read -- [8.1] assigns numbers at the boundary -- and that
/// send must succeed: the task "has not ended". So what a handle resolves to is a place in
/// the registry, and the boundary is what turns it into a task.
///
/// Read from a running task's thread, so it reads the registry outside a boundary. Sound
/// for the vector itself under ADR-017 rule 3 -- it grows only at step 4, while every task
/// is parked, so no push can race this read -- and both fields it reads are written only
/// at a boundary.
pub(crate) fn slot_of_handle(handle: i64) -> Option<usize> {
    let slot = (handle >> 32) as usize;
    let generation = handle & 0xffff_ffff;
    let table = registry();
    let Some(entry) = table.get(slot) else {
        // Past the end of the vector: a slot a `spawn` reserved in this very round, which
        // step 4 has not pushed yet (ADR-017 rule 3 -- only a boundary grows the vector).
        // Its task has certainly not ended, so a `send` to it succeeds; the bound is the
        // reservation counter, so that a handle out of thin air is still refused.
        return (slot < sched::reserved_slots()).then_some(slot);
    };
    // A reserved slot has generation 0 and the handle names 1: the `spawn` that reserved it
    // promised the generation step 4 will give it. Both are accepted, and nothing else is.
    if entry.generation != generation && !(entry.generation == 0 && generation == 1) {
        return None;
    }
    if entry.ended {
        return None;
    }
    Some(slot)
}

/// Has the task in this slot ended? For `answer` [8.2].
///
/// A reply outlives its task -- the cell is program-wide, because every copy of the word
/// counts against one cell -- so what `answer` has to ask is not whether the reply is still
/// good but whether the queue it names is still there. A handle cannot be used for this:
/// the slot comes from the cell, which holds no generation of its own.
///
/// Read from a running task's thread, which is sound for the reason `slot_of_handle`'s read
/// is: the vector grows only at step 4, and `ended` is written only at a boundary.
pub(crate) fn task_has_ended(slot: usize) -> bool {
    registry().get(slot).is_none_or(|entry| entry.ended)
}

/// Has every child of the task in this slot ended? [8.11]
pub(crate) fn children_have_ended(slot: usize) -> bool {
    let table = registry();
    let ended: Vec<bool> = table.iter().map(Slot::has_ended).collect();
    (0..table.len())
        .filter(|&other| other != slot && table[other].status().parent == slot)
        .all(|other| ended[other])
}

/// Is this task closing, and not inside a deferred call? [8.11]
///
/// The two flags together are the whole rule. Bit 0 says the closing wave reached this
/// task; bit 2 says generated code is running a deferred call, where "an interruption point
/// ... never raises `Closed`, so clean-up can block". Without the second, a closing task
/// whose clean-up blocks would raise `Closed` inside its own clean-up, for ever.
pub(crate) fn closing_here() -> bool {
    let flags = task().flags as u64;
    flags & abi::task::FLAG_CLOSING != 0 && flags & abi::task::FLAG_TEARDOWN == 0
}

/// Is this task marked -- cancelled or finished [8.11]?
///
/// For the new-work rule, which fires earlier than `Closed` at an interruption point: a
/// task is marked as soon as the closure reaches it, and becomes closing only once what it
/// waits for has ended.
pub(crate) fn marked_here() -> bool {
    let slot = own_slot();
    registry()
        .get(slot)
        .is_some_and(|entry| entry.status().marked())
}

/// Throw away this task's queued messages, for a `Closed` that wins over them [8.11].
///
/// "At `await` ... it is raised even if a message is receivable ... and the queued messages
/// are discarded." Released rather than dropped: each is a graph of this task's own objects,
/// and [7.6] frees a graph through its descriptor. The steps are not charged -- the task is
/// closing and this is the runtime tidying up after it, not the program releasing anything.
pub(crate) fn discard_own_queue(ty: *const TypeDesc) {
    let roots: Vec<*mut u8> = state().queue.drain(..).collect();
    for root in roots {
        let mut place = root;
        // Sound: each root is a live object of this task's, written by step 5's adoption,
        // and `ty` is the descriptor of the queue's own message type.
        let _ = unsafe { alm_release(&raw mut place, ty) };
    }
}

/// Is the task in this slot marked [8.11], or has it ended?
///
/// What `spawn` asks of a `mailbox` argument [8.10]: "`spawn` raises `DeadTask` if a
/// mailbox argument names a task that is marked or has ended, judged by the state at the
/// start of the round. This is what stops new holders from appearing once a task is
/// closing."
///
/// Read from a running task's thread, which is "the state at the start of the round" by
/// construction: both fields are written only at a boundary, and the vector grows only at
/// step 4.
pub(crate) fn task_is_marked(slot: usize) -> bool {
    match registry().get(slot) {
        // Past the end of the vector: a slot a `spawn` reserved in this very round, which
        // step 4 has not pushed yet (ADR-017 rule 3). Such a task has not run a single
        // statement, so it has neither finished nor been cancelled, and it is not marked.
        // `slot_of_handle` has already refused a slot beyond the reservation counter, so
        // this is a reservation and not a word out of thin air. Reading it the other way
        // makes `spawn(client, link(s), ...)` raise `DeadTask` for a `store` spawned in the
        // same round, which is [8.10]'s rule turned against the program it is there to help.
        None => false,
        Some(entry) => entry.has_ended() || entry.status().marked(),
    }
}

/// The task in a registry slot, for the boundary phase, if it is there to receive.
///
/// `None` for a slot whose task has ended and for one that is still only reserved -- a
/// message to either is discarded, which is what [8.2] says of a receiver that has ended:
/// "a message that is still queued when a task ends is discarded". A reserved slot at step
/// 5 is a task whose `spawn` was refused by a limit [8.1], so there is nobody to deliver
/// to there either.
pub(crate) fn live_task_at_boundary(slot: usize) -> Option<&'static mut TaskState> {
    let table = slots_at_boundary();
    let entry = table.get_mut(slot)?;
    if entry.ended {
        return None;
    }
    entry.state.as_deref_mut()
}

/// Mark this task as finished, for step 3 of the next boundary [8.3], [8.1].
///
/// "A task **finishes** when its body returns or an exception leaves it." Written from the
/// task's own thread into its own state, which is ADR-017 rule 1; the boundary is what
/// turns it into the slot's `ended`, because the slot belongs to the registry and not to
/// any one task.
/// The thread is done with the task: its body has returned and its deferred calls have run.
///
/// Step 3 may end it from here on, which is what [8.11] step 6 makes ending mean. Separate
/// from `mark_finished` because the body's own deferred calls run *between* the two.
pub(crate) fn mark_returned() {
    let slot = own_slot();
    if let Some(entry) = registry().get_mut(slot) {
        entry.status_mut().returned = true;
    }
}

pub(crate) fn mark_finished() {
    state().finished = true;
    // "A task is **finished** when its body has returned or an exception has left it"
    // [8.11]. In the slot as well, because the closure asks it of a task that has ended --
    // "if X is finished then every descendant of X is cancelled" holds whether or not X is
    // still there to be asked.
    let slot = own_slot();
    if let Some(entry) = registry().get_mut(slot) {
        entry.status_mut().finished = true;
    }
}

/// Step 3 of the boundary [8.3]: "Tasks that ended are recorded."
///
/// Only the recording so far. Discarding their queues and ending their views, and the
/// whole of [8.11]'s order -- children first, deferred calls last -- is the ending slice's.
pub(crate) fn record_ended_tasks() {
    let table = slots_at_boundary();
    let ended: Vec<bool> = table.iter().map(Slot::has_ended).collect();
    let finished: Vec<bool> = table.iter().map(|slot| slot.status().returned).collect();
    let mut now: Vec<usize> = Vec::new();
    for slot in 0..table.len() {
        if ended[slot] || !finished[slot] {
            continue;
        }
        // "A task ends in a fixed order: everything it started ends first" [8.11], and "A
        // task ends when its deferred calls have run". Being *finished* is not being ended:
        // a task whose body has returned waits here for its children, which is what makes
        // `awaitEnd(h)` on a parent mean what [8.10] says it means. Ending it as soon as its
        // body returned would have a parent answer `ended` while its own children still ran.
        let children_gone = (0..table.len())
            .filter(|&other| other != slot && table[other].status().parent == slot)
            .all(|other| ended[other]);
        if children_gone {
            now.push(slot);
        }
    }
    let table = slots_at_boundary();
    for slot in &now {
        table[*slot].end();
    }
    // "their queues are discarded and their views end" [8.3] step 3.
    for slot in now {
        discard_queue_of(slot);
        // [8.12] clause (d): "a `view` costs 1 plus the units of its last version for
        // every task that can reach it ... When the owner ends, it adds the size of the
        // last version to those tasks' units allocated since (8.5) and checks the limits
        // at that boundary."
        //
        // Added to the holder's live size, which is the counter this runtime checks
        // against the limit, and the check is made here rather than left to the holder's
        // next allocation: the clause says "at that boundary", and a holder that is over
        // may never allocate again. `OutOfMemory` is owed rather than raised for the
        // reason every boundary exception is -- the task is parked, and `deliver_to_self`
        // is the only door into it.
        for (holder, units) in view::end_views_of(slot) {
            let number = match slots_at_boundary()[holder].state.as_mut() {
                Some(state) => {
                    state.block.live = state.block.live.saturating_add(units);
                    if state.block.live <= state.block.limit {
                        continue;
                    }
                    state.block.number
                }
                None => continue,
            };
            owe_exception(number, alm_core::Predefined::OutOfMemory as i64);
        }
    }
}

/// A queue's objects, released when the task that would have received them has ended
/// [8.3] step 3.
///
/// The messages are objects of *this* task's heap -- step 5 adopted them into its table --
/// so they are released here rather than discarded as a `Copied` is. The task's thread is
/// gone, so nothing else will ever do it.
fn discard_queue_of(slot: usize) {
    let Some(state) = slots_at_boundary()[slot].state.as_mut() else {
        return;
    };
    // Drained rather than walked, so a release that somehow re-entered could not see the
    // same root twice.
    let roots: Vec<*mut u8> = state.queue.drain(..).collect();
    let _ = roots;
    // The descriptor of each message's type is not recorded with the message -- a queue
    // holds roots and the *receiver's* code knows the type -- so the objects cannot be
    // walked from here. They are given back when the process exits; `TODO.md` records it.
}

/// Is this task running a `share` initializer [4.2]?
pub(crate) fn in_share_initializer() -> bool {
    share::in_initializer()
}

/// `--shared-memory` [8.9]: "size limit of the shared region, in size units".
pub(crate) fn shared_memory_limit() -> i64 {
    option("shared_memory")
}

/// Give the pseudo-task of [4.2] its own limits.
///
/// "An initializer is limited by the step budget, the memory limit and the shared-region
/// limit, all of them compiler options (8.9)", and two of the three are the initializer's
/// own: `--init-steps` and `--init-memory`, not `--steps` and `--memory`. The initializers
/// run before round 1 on the process's own thread, which is the thread the initial task
/// will later run on, so the limits are set here and the initial task's are restored when
/// the last initializer has run.
pub(crate) fn begin_initializer() {
    let block = state().block_at_boundary();
    block.steps = option("init_steps");
    block.limit = option("init_memory");
    // "with a private heap": the units of the last initializer are not this one's. The
    // objects themselves are not freed -- an initializer's heap goes away with its
    // pseudo-task, and [4.2] gives the region what it sealed -- so this is a leak until the
    // process exits, recorded in `TODO.md`.
    block.live = 0;
}

/// Put the initial task's own limits back, once every initializer has run [4.2], [8.9].
///
/// Only `main` calls it, and `main` is not compiled under `cfg(test)`, so neither is this.
#[cfg(not(test))]
pub(crate) fn end_initializers() {
    let block = state().block_at_boundary();
    block.steps = option("steps");
    block.limit = option("memory");
    block.live = 0;
}

/// This task's own inbox value [8.2].
///
/// An `inbox of R` "can be used only by the task that owns it", so the value does not have
/// to name anything a program could compute with -- it only has to be this task's. The
/// handle word of its own slot is used because it is already a name for the task, and
/// because a mismatch then says which task the inbox belonged to rather than only that it
/// was wrong.
pub(crate) fn own_inbox() -> i64 {
    let number = task().number;
    let table = registry();
    for (slot, entry) in table.iter().enumerate() {
        let Some(state) = entry.state.as_ref() else {
            continue;
        };
        if state.block.number == number {
            return ((slot as i64) << 32) | entry.generation;
        }
    }
    0
}

/// `alm_inbox()`: this task's own inbox word (abi §12.4).
///
/// Called only by the `alm_start` wrapper, for the `inbox` form of `start` [9.1]. A
/// spawned task's inbox arrives in its word block, bound by step 4; the initial task has
/// no `spawn` to have been bound at, so it asks.
#[unsafe(no_mangle)]
pub extern "C" fn alm_inbox() -> i64 {
    own_inbox()
}

/// Owe an exception to the task that sent a message which did not fit [8.2].
///
/// **Not** the pending-failure slot. That one holds a *child's* failure and keeps the
/// lowest-numbered of several [8.6]; this is the task's own exception, which [8.2] hands
/// to "its sender's next return from `sync` or `await`". Putting it in the failure slot
/// would make the lowest-number rule decide between a child's failure and the task's own
/// mistake, which is not a comparison [8.6] describes.
///
/// Called from inside the boundary phase, so reaching another task's state is ADR-017
/// rule 2 rather than rule 1 broken. A sender that has already gone has nothing to be told
/// and no `sync` left to tell it at.
pub(crate) fn owe_exception(number: i64, exception: i64) {
    for state in registry_at_boundary() {
        if state.number_at_boundary() == number {
            state.owed = Some(exception);
            return;
        }
    }
}

/// Bind this thread to the task in `slot`, which step 4 has already numbered and filled.
///
/// The claim is the same one `state` makes and for the same reason (ADR-017 rule 1): a
/// thread takes an entry that no live thread holds, and says so rather than assuming it.
pub(crate) fn bind_thread_to(slot: usize) {
    // Sound by ADR-017 rule 3: the vector is grown only at step 4, every task is parked
    // while that happens, and this thread was created after that step finished.
    let table = registry();
    let state = table[slot]
        .state
        .as_mut()
        .expect("step 4 filled this slot before starting its thread")
        .as_mut();
    let current = std::ptr::from_mut(state);
    #[cfg(debug_assertions)]
    {
        let owner = unsafe { (*current).owner };
        assert!(
            owner.is_none(),
            "two threads for one task: slot {slot} is owned by {owner:?} and was reached \
             from {:?} (ADR-017 rule 1)",
            std::thread::current().id()
        );
        unsafe { (*current).owner = Some(std::thread::current().id()) };
    }
    CURRENT.with(|c| c.set(current));
}

/// A task's body has returned [8.1]: "A task **finishes** when its body returns or an
/// exception leaves it."
///
/// Its files are closed here, for the reason the initial task's are closed in `main`:
/// [9.3] closes a task's files "when the task ends", and this task is the only one that
/// may touch them. Ending proper -- waiting for what it started, running its outermost
/// deferred calls -- is [8.11] and the ending slice's.
pub(crate) fn finish_task(status: i32) {
    // [8.11] step 6: "A task ended by `Closed` leaving its body counts as a normal end, and
    // is not a failure." So it is not written to the report, it is not delivered to the
    // parent, and it does not set the exit status -- the whole point of cancel is that a
    // task stopped on purpose is not a task that went wrong.
    if status != abi::status::OK && i64::from(task().inflight) == closed_exception() {
        return;
    }
    if status != abi::status::OK {
        // Recorded, not written. [8.6] puts the report at step 8 -- "When a failed task has
        // ended, its failure is handled at step 8 of the boundary" -- and it has to be
        // there, because the report names the parent, and whether this task has even ended
        // depends on children of its own [8.11].
        //
        // Recorded in the *slot* and not the state: [8.10] makes `failed(h)` answerable
        // about a child that has ended, and the state is gone by then. The exception comes
        // from the task block, where `alm_raise` left it -- this thread owns the task, so
        // it is the one that can still read it.
        let exception = i64::from(task().inflight);
        let slot = own_slot();
        if let Some(entry) = registry().get_mut(slot) {
            let status = entry.status_mut();
            status.failed = true;
            status.exception = exception;
        }
    }
}

/// The `Closed` exception's number, for the ending rules [8.11].
pub(crate) fn closed_exception() -> i64 {
    alm_core::Predefined::Closed as i64
}

/// Step 2 of the boundary [8.3]: "Closing tasks whose grace counter has reached `--grace`
/// are stopped."
///
/// The backstop is the last link in [8.11]'s termination argument. Everything else in that
/// chain is structural -- the numbering forbids cycles of waits, and the new-work rule stops
/// the tree growing -- but whether a *particular* closing task stops depends on code the
/// program wrote. A loop with no interruption point never sees `Closed`; a clean-up blocked
/// on a remote service never returns. Without the backstop either one hangs every task above
/// it, since a parent waits for its children.
pub(crate) fn run_the_backstop() {
    let allowed = option("grace");
    let mut stop: Vec<usize> = Vec::new();
    for (slot, entry) in slots_at_boundary().iter_mut().enumerate() {
        if entry.ended || !entry.status.closing {
            continue;
        }
        // Slot 0 is the initial task, whose thread is the process's own. The stop cannot be
        // a thread that never runs again, the way it is for every other task: abandoning
        // that one leaves nobody to return an exit status. [8.11] does apply the backstop to
        // it -- the initial task is a task -- and what the stop *does* for it is end the
        // process with the signal's status.
        //
        // Only when a signal is what made it closing. The other way slot 0 becomes closing
        // is the ordinary one: "When the initial task finishes, it is marked", and then its
        // body has already returned and its thread is in the teardown waiting for children
        // that have backstops of their own. Counting rounds against *that* would stop the
        // program for taking too long to exit, which is the opposite of what the counter is
        // for. With a signal there is a body still running, and "A loop with no interruption
        // point is stopped by the counter alone" is reachable at slot 0 like anywhere else.
        if slot == 0 && signal::status().is_none() {
            continue;
        }
        let Some(state) = entry.state.as_deref_mut() else {
            continue;
        };
        match judge_grace(state.parked, state.grace, allowed) {
            Backstop::Untouched => {}
            Backstop::Advanced(to) => state.grace = to,
            Backstop::Stop => stop.push(slot),
        }
    }
    for slot in stop {
        if slot == 0 {
            // Last, because it does not return: any other task the same boundary stopped is
            // stopped first. Nothing of those matters to the status, but the order is the
            // one [8.11] states for every other wave and there is no reason to invert it
            // here.
            signal::stop_the_program();
        }
        stop_task(slot);
    }
}

/// What step 2 does to one closing task [8.11].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Backstop {
    /// Left alone: it did not run in the round that is ending.
    Untouched,
    /// Its counter advances to this.
    Advanced(i64),
    /// Its grace is spent.
    Stop,
}

/// The backstop's decision about one task, as a rule and nothing else.
///
/// Separated from the registry, the threads and the files for the reason step 4's ordering
/// is: the rule is what [8.11] states, and a test of it should not need a round to run in.
pub(crate) fn judge_grace(parked: sched::Parked, counter: i64, allowed: i64) -> Backstop {
    // "A task that is idle repaying a budget debt is not counted." Not counted and not
    // judged either: the rounds it spent idle are not rounds it was given to finish in, so
    // stopping it on them would charge it for time it never had.
    if parked == sched::Parked::Repaying {
        return Backstop::Untouched;
    }
    // Compared before the advance, which is what makes `--grace` mean what [8.9] calls it:
    // "rounds a closing task may run before it is stopped". Advancing first would make 0 and
    // 1 the same limit, and [8.9] allows 0 on purpose -- stop at the next boundary.
    if counter >= allowed {
        return Backstop::Stop;
    }
    Backstop::Advanced(counter + 1)
}

/// Stop one task at the boundary [8.11], without running its remaining deferred calls.
///
/// "The runtime closes its files and listeners and ends its publishers, and the task counts
/// as ended at that boundary." Listeners and publishers do not exist yet; files do, and
/// closing them here is the whole reason the runtime has to do it: the task's own clean-up
/// is what is being skipped.
fn stop_task(slot: usize) {
    let table = slots_at_boundary();
    let Some(entry) = table.get_mut(slot) else {
        return;
    };
    if let Some(state) = entry.state.as_deref_mut() {
        file::close_table_at_boundary(state.files_at_boundary());
    }
    entry.status_mut().stopped = true;
    // Ended here and not left to step 3, which comes next: [8.11] says "the task counts as
    // ended at that boundary", and step 3 would wait for children this task will now never
    // outlive.
    entry.end();
}

/// Has this task been stopped by the backstop? Read by its own thread, after a `park`.
pub(crate) fn own_task_was_stopped() -> bool {
    if state_if_bound().is_none() {
        return false;
    }
    let slot = own_slot();
    registry()
        .get(slot)
        .is_some_and(|entry| entry.status().stopped)
}

/// Record why this task is parked, for step 2 [8.11].
///
/// Called with the gate's lock held, which is what makes it sound for the thread running
/// the steps to read: the mutex orders this write before that read.
pub(crate) fn note_park_reason(why: sched::Parked) {
    if let Some(state) = state_if_bound() {
        state.parked = why;
    }
}

/// Add to the grace budget the time this task has just spent parked [8.11].
///
/// Charged only while the task is closing, and *not* while it is in a deferred call: the
/// budget is there to bound clean-up, and the teardown flag is how the runtime knows
/// clean-up is what is running. Called by the task's own thread after it wakes.
pub(crate) fn note_blocked_time(millis: u128) {
    let Some(state) = state_if_bound() else {
        return;
    };
    if state.block.flags as u64 & abi::task::FLAG_CLOSING == 0 {
        return;
    }
    state.grace_blocked = state
        .grace_blocked
        .saturating_add(i64::try_from(millis).unwrap_or(i64::MAX));
    if state.grace_blocked >= option("grace_time") {
        state.grace_timed_out = true;
    }
}

/// Has this task used up its grace budget? [8.11]
///
/// Sticky, and the stickiness is the rule rather than an implementation shortcut: "the
/// blocking call the task is in raises `Timeout`, and so does every later blocking call it
/// makes". A closing task stays closing, so there is nothing to clear it.
pub(crate) fn grace_time_used_up() -> bool {
    state_if_bound().is_some_and(|state| state.grace_timed_out)
}

/// This thread's own registry slot.
///
/// A scan, like `own_inbox`'s, and for the same reason: the thread-local holds the state's
/// address and not its index. "Optimise later" -- the slice that gives a thread its slot
/// number directly is the one that stops this being O(tasks).
pub(crate) fn own_slot() -> usize {
    let number = task().number;
    registry()
        .iter()
        .position(|entry| {
            entry
                .state
                .as_deref()
                .is_some_and(|state| state.block.number == number)
        })
        .unwrap_or(0)
}

/// Close this task's files, once a boundary has written what they held.
///
/// [9.3]: "A task's files are closed, in the order opened, when the task ends." Closing
/// flushes, and a flush from this thread would put the bytes on the terminal in whatever
/// order the threads finished -- which is exactly what [8.3] step 1 exists to prevent:
/// "Buffered output is written in task-number order." So the task parks first, the
/// boundary writes every task's buffer in order, and this then closes files that have
/// nothing left in them.
pub(crate) fn close_task_files() {
    file::close_all();
}

thread_local! {
    /// This thread's own entry, as a raw pointer (ADR-017). Null until the thread is
    /// given one, which `main` does for the initial task and `spawn` will do for the
    /// rest.
    static CURRENT: std::cell::Cell<*mut TaskState> =
        const { std::cell::Cell::new(std::ptr::null_mut()) };
}

/// This thread's task state.
///
/// Creates the initial task's entry on first use. That is for the runtime's own tests,
/// which have no `main` to set one up and which must still be able to allocate and write
/// -- and for a program, where `main` goes through here before anything else runs, so the
/// entry exists before any compiled code can ask for it.
/// This thread's task state, if it has one, and nothing if it has not.
///
/// `state()` creates and *claims* the initial task's entry when a thread has none, which is
/// what the runtime's own tests need. The boundary's bookkeeping must not do that: a thread
/// parked at the gate that is not bound to a task is not a task, and claiming entry 0 for it
/// trips ADR-017 rule 1 -- which is a panic inside the gate, and a thread that panics there
/// never arrives, so every other thread waits for a round that cannot end.
pub(crate) fn state_if_bound() -> Option<&'static mut TaskState> {
    let current = CURRENT.with(std::cell::Cell::get);
    if current.is_null() {
        return None;
    }
    // Sound: non-null means this thread was bound, and the entry it points at is owned by
    // the registry for as long as the thread lives.
    Some(unsafe { &mut *current })
}

pub(crate) fn state() -> &'static mut TaskState {
    let mut current = CURRENT.with(std::cell::Cell::get);
    if current.is_null() {
        let table = registry();
        if table.is_empty() {
            // [8.1]: "The program starts with one task, the initial task, number 1".
            let mut slot = Slot::reserved();
            slot.fill(TaskState::new(1));
            // Beside the slot as well, for the reason step 4 records it for every other
            // task: a report names the parent by number, and the initial task is the parent
            // of everything the program starts.
            slot.status_mut().number = 1;
            table.push(slot);
        }
        current = std::ptr::from_mut(
            table[0]
                .state
                .as_mut()
                .expect("the initial task's slot is filled above")
                .as_mut(),
        );
        // Claimed, not assigned: an entry that another live thread owns is ADR-017
        // rule 1 broken, and overwriting the owner here would be the assertion below
        // quietly agreeing with whatever happened. `rebind` is how a thread that is
        // *meant* to take over an entry says so.
        #[cfg(debug_assertions)]
        {
            let owner = unsafe { (*current).owner };
            assert!(
                owner.is_none(),
                "two threads for one task: entry 0 is owned by {owner:?} and was reached \
                 from {:?} (ADR-017 rule 1)",
                std::thread::current().id()
            );
            unsafe { (*current).owner = Some(std::thread::current().id()) };
        }
        CURRENT.with(|c| c.set(current));
    }
    // Sound by ADR-017 rule 1: this pointer is this thread's own entry, the entry is
    // boxed so it never moves, and no other thread touches it outside a boundary.
    let state = unsafe { &mut *current };
    #[cfg(debug_assertions)]
    debug_assert_eq!(
        state.owner,
        Some(std::thread::current().id()),
        "a task's state reached from a thread that does not own it (ADR-017 rule 1)"
    );
    state
}

/// Hand this thread's entry back, so another thread may claim it.
///
/// For the runtime's own tests, which run one at a time under a mutex but on whatever
/// thread the harness picks: serially sharing the initial task's entry is legitimate,
/// and without a way to say so the claim in `state` could only be made true by never
/// checking it.
#[cfg(test)]
pub(crate) fn release_for_tests() {
    let current = CURRENT.with(std::cell::Cell::get);
    if !current.is_null() {
        #[cfg(debug_assertions)]
        unsafe {
            (*current).owner = None;
        }
        CURRENT.with(|c| c.set(std::ptr::null_mut()));
    }
}

/// This task's block (abi §2).
///
/// The single accessor, which is what keeps ADR-017's change contained: moving the state
/// from a `static` into the registry changed this function and nothing that calls it.
pub(crate) fn task() -> &'static mut Task {
    &mut state().block
}

// -- The heap ------------------------------------------------------------------

/// One entry of the object table, `abi.md` §11.
///
/// It outlives every object that occupies its handle, which is the whole point: a
/// `StaleTap` has to be answerable *after* the object is gone, and the object's own
/// storage is exactly what the next allocation reuses.
#[derive(Clone, Copy)]
struct Entry {
    payload: *mut u8,
    generation: u32,
    /// Payload bytes, needed to free it again.
    bytes: usize,
    align: usize,
}

/// Handles of released objects, newest first (abi §11's `free`).
///
/// Reuse is not an optimisation here: without it a loop that allocates and releases
/// grows the table without bound, while the program's live size stays flat — and the
/// generation never has to separate anything, because no handle ever has two occupants.
///
/// With reuse the table is bounded by the objects live **at once**, and that is bounded
/// by `--memory`: [8.4] gives every object a leading 1 for its header, so no object
/// costs less than one unit and a task cannot hold more live objects than it has units.
/// The bound is not `--handles`, which [8.9] spends on "open files and sockets per task
/// (9.3, 9.7)" — a different resource with a different exception. Charging object
/// handles to it meant a program holding 1025 small objects was refused with
/// `OutOfMemory` while its memory limit had room to spare, and would have let a `new`
/// consume the budget a later `open` needed.
fn free_handles() -> &'static mut Vec<usize> {
    &mut state().free
}

fn objects() -> &'static mut Vec<Entry> {
    &mut state().objects
}

/// The prefix every heap object carries: `{ i64 length, i64 handle }` (`abi.md` §11).
const PREFIX: usize = abi::object::PREFIX as usize;

/// An object's payload in **bytes** and its size in **units** (`abi.md` §13).
///
/// Two different questions, which the descriptor answers separately. The unit table
/// prices the program and is normative for `OutOfMemory` [8.4]; bytes describe the
/// machine (§3.1, §11). They diverge for `byte`, an eighth of a unit inside an array and
/// one byte of storage.
///
/// # Safety
/// `ty` is a type descriptor, or null.
///
/// **Saturating throughout.** `n` is the program's number, so every product here can
/// overflow: `new(array of int, maxint)` wrapped `n * element` to a far smaller buffer,
/// which is a heap overflow on the first index past it, and could wrap the unit count
/// negative so that the limit check in `alm_new` passed trivially. Saturating instead
/// makes both answers *too large*, which the limit check and the allocator then refuse --
/// [8.5] wants `OutOfMemory` for a length this size, and refusing is how it says so.
unsafe fn shape(ty: *const TypeDesc, n: i64) -> (usize, i64) {
    // Negative lengths are refused in `alm_new` before this is called; clamping here as
    // well keeps the casts below from wrapping if another caller ever appears.
    let n = n.max(0);
    let bytes = |per: usize| (n as usize).saturating_mul(per);
    if ty.is_null() {
        return (bytes(abi::WORD as usize), n.saturating_add(1));
    }
    let element = unsafe { (*ty).element_bytes } as usize;
    if element == 0 {
        // A record: its size is a property of the type, so the descriptor carries it and
        // the length at the call site is 0.
        let units = i64::from(unsafe { (*ty).units });
        return (
            (units.max(1) as usize - 1) * abi::WORD as usize,
            units.max(1),
        );
    }
    // [8.4] counts a `byte` as an eighth of a unit, rounded up, and `element_bytes == 1`
    // is exactly the `byte` case [7.3].
    let elements = n as u64;
    let payload = if element == 1 {
        elements.div_ceil(8)
    } else {
        // "`ref array of T`: 1 + n × size(T)" [8.4]. The element's unit count is in the
        // descriptor because the length is not in the type; it used to be assumed 1,
        // which priced an array of three-unit records as an array of words and put the
        // runtime's live size at odds with the charge the compiler had already emitted.
        let per = i64::from(unsafe { (*ty).units }).max(1) as u64;
        elements.saturating_mul(per)
    };
    (
        bytes(element),
        i64::try_from(payload).unwrap_or(i64::MAX).saturating_add(1),
    )
}

// -- Entry points (abi §7) -------------------------------------------------------

/// `() -> ptr` — the current task block.
#[unsafe(no_mangle)]
pub extern "C" fn alm_task() -> *mut Task {
    task()
}

/// `(ptr frame) -> i32` — push a frame, and enforce `--depth` [8.9].
///
/// The frame's storage joins the live size here and leaves it in `alm_leave`: [8.5.1]
/// counts frames, which is why the descriptor carries a word count at all.
/// # Safety
/// `frame` is the caller's own zeroed frame with its descriptor stored (abi §3).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alm_enter(frame: *mut Frame) -> i32 {
    let t = task();
    // "No site yet" (abi §3), before anything can fail: 0 is a real site index, so a
    // zeroed frame names whichever expression happens to be site 0, and a report that
    // names the wrong expression is worse than one that names none. Set first, so a
    // frame that fails the checks below is still readable if anything reaches it.
    //
    // Sound: `frame` is the caller's own `alloca`, zeroed, with its descriptor stored.
    unsafe { (*frame).site = -1 };
    if t.depth >= option("depth") {
        raise(alm_core::Predefined::StackOverflow);
        return abi::status::RAISED;
    }
    // Sound: `frame` is the caller's own `alloca`, already zeroed, with its descriptor
    // stored (abi §3).
    let words = unsafe { (*(*frame).desc).words } as i64;
    if t.live + words > t.limit {
        raise(alm_core::Predefined::OutOfMemory);
        return abi::status::RAISED;
    }
    unsafe {
        (*frame).prev = t.frames.cast();
    }
    t.frames = frame.cast();
    t.depth += 1;
    t.live += words;
    abi::status::OK
}

/// `(ptr frame) -> void` — pop a frame and uncount its storage.
///
/// It does **not** release what the frame owns: generated code does that, on every exit
/// path, because [5.1] runs the deferred calls first and this entry point has no way to.
/// # Safety
/// `frame` is the frame this task most recently entered (abi §3).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alm_leave(frame: *mut Frame) {
    let t = task();
    let words = unsafe { (*(*frame).desc).words } as i64;
    t.frames = unsafe { (*frame).prev }.cast();
    t.depth -= 1;
    t.live -= words;
}

/// `(i64 steps) -> i32` — subtract, then test [8.4]. A **status**, not a park flag.
///
/// Subtract *unconditionally* and test afterwards: "an operation cannot be interrupted:
/// if it costs more than the budget left, it completes and the balance goes negative".
/// The balance is signed for the same reason — an unsigned one would wrap into an
/// enormous positive budget at exactly the moment the task should stop.
///
/// A spent budget is handled here and not by the caller. Parking is "not an interruption
/// point" [8.4]: the task simply does not run until a refresh, which is nothing generated
/// code can observe or needs to branch on. `--strict-steps` is the case that *is*
/// observable — "a task whose balance has reached zero or below raises `OutOfSteps` at
/// the next step it is charged" — and that is what the status carries.
#[unsafe(no_mangle)]
pub extern "C" fn alm_charge(steps: i64) -> i32 {
    let t = task();
    // A charge is never negative: every row of [8.4] is a cost. Clamped rather than
    // trusted, because this is the trust boundary -- a negative amount *grants* budget,
    // and the one that got here came from a run-time price whose arithmetic had wrapped,
    // which turned a refused allocation into an enormous budget and `--strict-steps` into
    // no limit at all. The emitted arithmetic saturates now; this is the net under it.
    t.steps = t.steps.saturating_sub(steps.max(0));
    if t.steps > 0 {
        return abi::status::OK;
    }
    if t.flags & abi::task::FLAG_STRICT_STEPS as i64 != 0 {
        raise(alm_core::Predefined::OutOfSteps);
        // "its balance is then set to `N` so that handlers and deferred calls can run"
        // [8.4] — without which the handler's own first charge would raise again, and a
        // program could never catch `OutOfSteps` at all.
        t.steps = option("steps");
        return abi::status::RAISED;
    }
    park();
    abi::status::OK
}

/// `(i64 steps) -> void` — spend the budget without raising or parking (abi §7).
///
/// The charges of a frame's teardown: the frame-unwind row, the deferred calls and the
/// owner releases. [8.4]'s "an operation cannot be interrupted" covers the exit, so the
/// balance goes negative and the task stops at its next ordinary charge -- in the caller,
/// or in whatever runs after the handler.
///
/// A separate entry point and not `alm_charge` with the status ignored, because ignoring
/// the status is not enough: under `--strict-steps` the charge *raises*, which overwrites
/// the exception in flight. A program that raised `IndexRange` reported `OutOfSteps`
/// against the right expression, and its deferred calls ran twice.
#[unsafe(no_mangle)]
pub extern "C" fn alm_charge_quiet(steps: i64) {
    let t = task();
    t.steps = t.steps.saturating_sub(steps.max(0));
}

/// Stop for the rest of the round, and resume in the next [8.3].
///
/// [8.3]: "`sync()` stops the caller for the rest of the round. It stays runnable and
/// resumes in the next round." The same call serves a spent budget [8.4] and a block on an
/// outside event, which differ only in the reason they give.
///
/// **Loops until the task can run.** A task whose balance is still at or below zero after
/// the refresh is idle repaying a debt — [8.4]: "the next round's refresh gives -0.5 `N`
/// and the task stays idle; the round after that it runs with 0.5 `N`" — so it parks
/// again. The round advances once per boundary and the task sits out as many as its debt
/// costs, rather than the boundary jumping the counter by the debt: with more than one
/// task, other tasks run in those rounds, and a counter that skipped them would give every
/// task a different idea of which round it is in.
pub(crate) fn park() {
    park_as(sched::Parked::Yielded);
}

/// `park`, saying why.
pub(crate) fn park_as(why: sched::Parked) {
    let mut why = why;
    loop {
        sched::park(why);
        // The refresh happened at step 10. A balance still at or below zero means the
        // debt is not paid and this task does not run in the round that just began.
        if task().steps > 0 {
            return;
        }
        why = sched::Parked::Repaying;
    }
}

/// `(ptr type, i64 n) -> ptr` — allocate, counting it into the live size [8.5.1].
///
/// Answers null when the allocation would pass the limit, having raised `OutOfMemory`:
/// its result is the object, so it has no status to return, and the caller branches on
/// the null (abi §11).
///
/// # Safety
/// `ty` is a type descriptor for the object being allocated, or null for an array of
/// words, and `n` is its length — 0 for a record, whose size the descriptor states.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alm_new(ty: *const TypeDesc, n: i64) -> *mut u8 {
    if n < 0 {
        raise(alm_core::Predefined::NegativeSize);
        return std::ptr::null_mut();
    }
    let (payload, cost) = unsafe { shape(ty, n) };
    let t = task();
    // Saturating: `cost` can be `i64::MAX` for a length `shape` had to clamp, and a sum
    // that wrapped would compare as *under* the limit -- the one case this check exists
    // to catch.
    if t.live.saturating_add(cost) > t.limit {
        raise(alm_core::Predefined::OutOfMemory);
        return std::ptr::null_mut();
    }
    let align = 8;
    // `from_size_align` refuses a size that rounding up to the alignment would overflow,
    // and `checked_add` the prefix before it: a layout this large is `OutOfMemory` [8.5],
    // not a panic. `expect` here aborted the process on `new(array of int, maxint)`.
    let layout = PREFIX
        .checked_add(payload)
        .and_then(|bytes| Layout::from_size_align(bytes, align).ok());
    let Some(layout) = layout else {
        raise(alm_core::Predefined::OutOfMemory);
        return std::ptr::null_mut();
    };
    let bytes = layout.size();
    // **Zeroed**, not merely allocated. Nothing initializes a fresh object: the compiler
    // emits the allocation and then the program's own assignments, so an `int` field
    // reads 0 and a `ref` field reads `nil` only because the storage came back zeroed
    // ([7.6], abi §11). Plain `alloc` is wrong here in a way that stays hidden until the
    // allocator reuses storage whose stale bytes are not zero -- a stale word in a `ref`
    // field is then released as if it were an object.
    // Sound: a non-zero size, a power-of-two alignment, and the result is checked.
    let base = unsafe { alloc_zeroed(layout) };
    if base.is_null() {
        raise(alm_core::Predefined::OutOfMemory);
        return std::ptr::null_mut();
    }
    let table = objects();
    // A released handle before a fresh one, so the table is bounded by the objects live
    // at once rather than by the objects ever allocated (abi §11). The generation moves
    // on at the *release*, so the entry already names a generation no live tap holds.
    let handle = match free_handles().pop() {
        Some(h) => {
            table[h] = Entry {
                payload: unsafe { base.add(PREFIX) },
                generation: table[h].generation,
                bytes,
                align,
            };
            h
        }
        None => {
            table.push(Entry {
                payload: unsafe { base.add(PREFIX) },
                // Generation 1, so that 0 is never a valid tap of anything.
                generation: 1,
                bytes,
                align,
            });
            table.len() - 1
        }
    };
    // The prefix: length first, because the bounds check of [7.3] reads it on every
    // index, then the handle, so that taking a tap from a `ref` is one load (abi §11).
    unsafe {
        base.cast::<i64>().write(n);
        base.add(8).cast::<i64>().write(handle as i64);
    }
    t.live += cost;
    unsafe { base.add(PREFIX) }
}

/// `(ptr place, ptr type) -> i64` — release a graph, returning the objects freed [8.4].
///
/// The count is the return value because [8.4] prices a release per object and that
/// number does not exist until the walk is done (abi §13). Releasing `nil` frees nothing
/// and costs nothing, which is what makes release idempotent (ir §3.4).
/// # Safety
/// `place` is a place holding a reference of the type `ty` describes, or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alm_release(place: *mut *mut u8, ty: *const TypeDesc) -> i64 {
    if place.is_null() {
        return 0;
    }
    let payload = unsafe { *place };
    if payload.is_null() {
        return 0;
    }
    // An object of a published version is given back to nobody [8.12]. The place is
    // cleared, because the caller is overwriting it and the word must not stay a reference
    // the next release would walk again; nothing else happens, and nothing is counted as
    // freed, because this task never owned the storage. See `message::READ_ONLY_HANDLE`.
    if unsafe { crate::message::is_read_only(payload) } {
        unsafe { *place = std::ptr::null_mut() };
        return 0;
    }
    let mut freed = 0;
    // An array whose elements hold references: one row describes the element, and every
    // element is walked by it (abi §13 kind 2). The length is in the object's own prefix,
    // which is the only place it is — the descriptor describes the type and the type does
    // not carry it.
    if !ty.is_null() && unsafe { (*ty).kind } == 2 {
        let row = unsafe { (*ty).members.read() };
        let stride = unsafe { (*ty).count }.max(1) as usize * abi::WORD as usize;
        let length = unsafe { payload.sub(PREFIX).cast::<i64>().read() };
        for i in 0..length.max(0) as usize {
            let at = unsafe { payload.add(i * stride) };
            match row.kind {
                k if k == abi::SlotKind::Owns as i32 => {
                    freed += unsafe { alm_release(at.cast::<*mut u8>(), row.ty) };
                }
                k if k == abi::SlotKind::Aggregate as i32 => {
                    freed += unsafe { release_inline(at, row.ty) };
                }
                _ => {}
            }
        }
    }
    // Depth first, in field order [7.6], and **before** the object itself: the fields
    // live in the storage that is about to be given back.
    if !ty.is_null() && unsafe { (*ty).kind } == 1 {
        let count = unsafe { (*ty).count } as usize;
        let members = unsafe { (*ty).members };
        for i in 0..count {
            let m = unsafe { members.add(i).read() };
            let at = unsafe { payload.add(m.word as usize * abi::WORD as usize) };
            match m.kind {
                k if k == abi::SlotKind::Owns as i32 => {
                    freed += unsafe { alm_release(at.cast::<*mut u8>(), m.ty) };
                }
                // An inline record or array that holds references: walked in place, so
                // its own storage is not freed — it is part of this object's.
                k if k == abi::SlotKind::Aggregate as i32 => {
                    freed += unsafe { release_inline(at, m.ty) };
                }
                // Kind 0 holds nothing; kind 2 is a borrow or a tap and is **never**
                // released [7.2], [7.6].
                _ => {}
            }
        }
    }
    let base = unsafe { payload.sub(PREFIX) };
    let length = unsafe { base.cast::<i64>().read() };
    let handle = unsafe { base.add(8).cast::<i64>().read() } as usize;

    let table = objects();
    // No entry for this handle means the prefix did not come from `alm_new` -- the word
    // being released was not a reference to a live object at all. Nothing can make that
    // right: freeing is impossible without the layout the entry holds, and carrying on
    // would return a plausible count and uncount storage that was never counted, so the
    // live size would quietly drift from what is actually held. It is a fault in the
    // runtime or in generated code, so it says so and stops rather than continuing with
    // accounting it knows to be wrong.
    let Some(entry) = table.get_mut(handle) else {
        panic!("alm_release: handle {handle} is not a live object (abi §11)");
    };
    // The generation moves on before the storage is reused, which is what makes a
    // later tap dereference answer `StaleTap` instead of reading a new object.
    // Never back to 0: 0 is the tap of `nil` and must not become a valid one.
    entry.generation = match entry.generation.wrapping_add(1) {
        0 => 1,
        g => g,
    };
    entry.payload = std::ptr::null_mut();
    let layout = Layout::from_size_align(entry.bytes, entry.align).expect("the layout it had");
    unsafe { dealloc(base, layout) };
    free_handles().push(handle);
    task().live -= unsafe { shape(ty, length) }.1;
    unsafe { *place = std::ptr::null_mut() };
    freed + 1
}

/// Walk an aggregate that lives *inside* another object: free what it owns, but not
/// itself, because its storage belongs to the object being released.
///
/// # Safety
/// `at` is the aggregate's storage and `ty` describes it.
unsafe fn release_inline(at: *mut u8, ty: *const TypeDesc) -> i64 {
    if ty.is_null() || unsafe { (*ty).kind } != 1 {
        return 0;
    }
    let count = unsafe { (*ty).count } as usize;
    let members = unsafe { (*ty).members };
    let mut freed = 0;
    for i in 0..count {
        let m = unsafe { members.add(i).read() };
        let field = unsafe { at.add(m.word as usize * abi::WORD as usize) };
        match m.kind {
            k if k == abi::SlotKind::Owns as i32 => {
                freed += unsafe { alm_release(field.cast::<*mut u8>(), m.ty) };
            }
            k if k == abi::SlotKind::Aggregate as i32 => {
                freed += unsafe { release_inline(field, m.ty) };
            }
            _ => {}
        }
    }
    freed
}

/// `(ptr place, ptr type) -> i64` — release the references inside storage the caller
/// holds, without freeing the storage (abi §7).
///
/// Slot kind 3: a local, a field or an element whose type is a record or a fixed-length
/// array that holds owning references. The storage is the frame's or the enclosing
/// object's, so there is no object header in front of it and `alm_release` -- which reads
/// one -- would walk whatever happened to lie there. Generated code calls this at a
/// return; the frame walk of abi §12.2 reaches the same slots by the same rule when an
/// exception leaves instead.
///
/// # Safety
/// `place` is the aggregate's storage and `ty` describes it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alm_release_inline(place: *mut u8, ty: *const TypeDesc) -> i64 {
    unsafe { release_inline(place, ty) }
}

/// `(ptr payload) -> i64` — the tap word for a reference (abi §11).
///
/// `(handle << 32) | generation`. The handle comes out of the object's own prefix, which
/// is why it is there: a `ref` is a bare payload pointer and has no other way to name its
/// object. A tap of `nil` is 0, and 0 is not a valid tap of anything — generation 0 is
/// never issued.
///
/// # Safety
/// `payload` is a reference to a live object, or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alm_tap(payload: *const u8) -> i64 {
    if payload.is_null() {
        return 0;
    }
    let handle = unsafe {
        payload
            .offset(abi::object::HANDLE as isize)
            .cast::<i64>()
            .read()
    };
    let generation = objects()
        .get(handle as usize)
        .map_or(0, |e| i64::from(e.generation));
    (handle << abi::object::GENERATION_BITS) | generation
}

/// `(i64 tap) -> ptr` — the payload a tap names, or null having raised `StaleTap` [7.6].
///
/// Null is the answer for a `nil` tap too, and that is not a conflation: reaching through
/// `nil` is `NilReference` and reaching through a stale tap is `StaleTap`, so the caller
/// tells the two apart by whether the tap word was 0 and asks this only the second
/// question. No status, for the same reason `alm_new` has none: the result is the object.
#[unsafe(no_mangle)]
pub extern "C" fn alm_deref(tap: i64) -> *mut u8 {
    if tap == 0 {
        return std::ptr::null_mut();
    }
    let handle = (tap >> abi::object::GENERATION_BITS) as usize;
    let generation = (tap & ((1 << abi::object::GENERATION_BITS) - 1)) as u32;
    match objects().get(handle) {
        // A live object of the generation the tap was taken at. A handle is reused, so
        // the generation is what separates its occupants; the null test catches the
        // window where it has been released and not yet reissued.
        Some(e) if e.generation == generation && !e.payload.is_null() => e.payload,
        _ => {
            raise(alm_core::Predefined::StaleTap);
            std::ptr::null_mut()
        }
    }
}

/// `(i32 exception, ptr module, ptr name) -> void` (abi §7).
/// # Safety
/// `module` and `name` are NUL-terminated program data, or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alm_raise(exception: i32, _module: *const u8, _name: *const u8) {
    report::capture(exception);
    task().inflight = exception;
}

/// `() -> void` — write the [7.5] report for the in-flight exception.
#[unsafe(no_mangle)]
pub extern "C" fn alm_report() {
    report::write();
}

/// Raise a predefined exception from inside the runtime.
pub(crate) fn raise(which: alm_core::Predefined) {
    // Sound: two nulls, which `alm_raise` documents as allowed.
    unsafe { alm_raise(which.index() as i32, std::ptr::null(), std::ptr::null()) };
}

/// Raise an exception the runtime is carrying as a table index rather than as a name.
///
/// A child's failure is recorded as the index it was raised with (ir §6) and delivered to
/// the parent later [8.6], so the name is long gone by then; the index is what crossed.
pub(crate) fn raise_indexed(exception: i64) {
    // Sound: as `raise`, and the index came from a raise in this same program.
    unsafe { alm_raise(exception as i32, std::ptr::null(), std::ptr::null()) };
}

// -- main ----------------------------------------------------------------------

/// The program's entry point. `almrt` owns it (abi §10).
///
/// Not compiled under `cfg(test)`: this crate's own test binary needs Rust's `main`,
/// and two entry symbols is a link error. The staticlib the programs link against is
/// built without `cfg(test)`, so it always has this one.
///
/// # Safety
/// Called by the C runtime with the usual `argc`/`argv`.
#[cfg(not(test))]
#[unsafe(no_mangle)]
pub extern "C" fn main(argc: i32, argv: *const *const u8) -> i32 {
    // Kept, for `args()` [9.1]. Taken from the C runtime's own arguments rather than
    // from `std::env`, because this is the program's `main` and nothing has run Rust's
    // start-up: what `std::env::args` would answer depends on an initializer that a
    // staticlib may or may not get linked in, and a silently empty argument list is the
    // worst available failure here.
    stdlib::keep_arguments(argc, argv);
    // Asked for before anything of the program runs, including the `share` initializers: a
    // signal during one of those is still a signal, and the handler's whole job is to store
    // two words, which is safe whatever is running.
    signal::install();
    // Test-only, and it changes nothing a program can see: `ALM_JITTER` perturbs the thread
    // interleaving so that the determinism property test has something to try to break.
    jitter::install();

    // The limits are the task's own, set when the task was made: `state()` creates the
    // initial task's entry on first use and `TaskState::new` reads the options there, so
    // every task gets them the same way and there is one copy of that rule.
    // [9.6] samples the clock "at the start of each round", and round 1 has no boundary in
    // front of it -- step 10 is what samples every later round. Sampled before the
    // initializers rather than after, because an initializer may call `now()`: [4.2] refuses
    // `sleep` there but not a reading, and a reading of zero would be a wrong answer.
    time::sample();
    // "Before round 1, the shared values are built" [4.2], [9.1]: before `start` runs, and
    // before the boundary has a round to be in. "If an exception leaves an initializer, or
    // a limit is exceeded, the program ends with status 1 before round 1, and the report
    // gives `(initialization of Module::Name)` in place of the task number."
    //
    // The report's own text is the initializer procedure's *name* -- lowering gives it that
    // form rather than a qualified one -- so nothing here has to compose it: the frame
    // chain [7.5] reads it from the descriptor like any other procedure's.
    if alm_shares() != abi::status::OK {
        report::write();
        let _ = std::io::stderr().flush();
        // Nothing is flushed from the initializer's buffers and no file is closed: [4.2]
        // makes a write in an initializer `BadContext`, so there is nothing of a program's
        // to lose, and the round boundary that would flush has not happened.
        return 1;
    }
    end_initializers();

    let mut code: i64 = 0;
    let status = alm_start(&mut code);
    // [8.11]: "A task ends in a fixed order: everything it started ends first." The
    // initial task is a task, so it waits here for the tasks it spawned -- and leaves the
    // round's party on the way in, or the boundary would wait for a task whose task body
    // has already returned.
    //
    // Marked finished first, and that is what makes the wait terminate rather than hang:
    // "if X is finished then every descendant of X is cancelled" [8.11], so the closure at
    // the next boundary cancels everything this program started, those tasks become closing
    // a wave later, and each raises `Closed` at its next interruption point. A worker
    // looping on `await` has no other way to stop.
    // [8.11] step 6: "A task ended by `Closed` leaving its body counts as a normal end, and
    // is not a failure." The initial task is a task, and under a signal this is the usual
    // way it ends -- `Closed` is raised at an interruption point, the frames unwind, and it
    // leaves the body. Read before the teardown, because `inflight` belongs to whatever ran
    // last and the clean-up below runs after this.
    //
    // `finish_task` applies the same rule to every other task. Two places because the
    // initial task does not go through it: its body is `start`, called from here, and what
    // `finish_task` does at the end of a spawned body, `main` does in the lines below.
    let closed = status != abi::status::OK && i64::from(task().inflight) == closed_exception();
    let status = if closed { abi::status::OK } else { status };
    mark_finished();
    sched::wait_until_no_tasks();
    // "A task's files are closed, in the order opened, when the task ends" [9.3] -- and
    // the program is a task. Closing flushes, so this is also the last boundary.
    file::close_all();
    if status != abi::status::OK {
        report::write();
        let _ = std::io::stderr().flush();
        return 1;
    }
    // [8.6]: "A failure that is never delivered makes the program's exit status 1." The
    // program's own result is otherwise whatever `start` returned, so a child that failed
    // with nobody watching is not silent.
    if any_failure_undelivered() {
        return 1;
    }
    // "When the program ends because of a signal, its status is 130 or 143" [8.11]. After
    // the shutdown and ahead of what `start` returned: a signalled program ran its clean-up
    // in [8.11]'s order and may well have returned a status on the way out, and the signal
    // is what the program ended *because of*.
    if let Some(status) = signal::status() {
        return status;
    }
    // [9.1]: "A `proc` form exits with status 0, and an `int` form exits with the value
    // it returns, which must be in 0 to 255". The range is checked at the `return`, so
    // by here it holds.
    code as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [8.11]: "The counter advances at each boundary at which the task is closing and ran
    /// in the round. A task that is idle repaying a budget debt is not counted. When the
    /// counter reaches `--grace`, the task is stopped."
    ///
    /// No registry and no threads: the decision is the rule, and nothing about it needs a
    /// round to happen in. The `Repaying` case is the one a corpus program cannot reach --
    /// it takes an operation priced above a whole budget, in a task that is already closing.
    #[test]
    fn the_grace_counter_counts_only_the_rounds_a_closing_task_ran() {
        use sched::Parked::{Outside, Repaying, Yielded};
        // Ran, and has grace left: the counter advances and nothing else happens.
        assert_eq!(judge_grace(Yielded, 0, 3), Backstop::Advanced(1));
        assert_eq!(judge_grace(Yielded, 2, 3), Backstop::Advanced(3));
        // Blocked on the outside world is still not idle: [8.11] excludes only the debt.
        assert_eq!(judge_grace(Outside, 0, 3), Backstop::Advanced(1));
        // Idle repaying a debt: not counted, and not stopped either.
        assert_eq!(judge_grace(Repaying, 0, 3), Backstop::Untouched);
        assert_eq!(judge_grace(Repaying, 3, 3), Backstop::Untouched);
        // The counter has reached the limit.
        assert_eq!(judge_grace(Yielded, 3, 3), Backstop::Stop);
        assert_eq!(judge_grace(Yielded, 4, 3), Backstop::Stop);
        // [8.9] allows `--grace 0` on purpose: stop at the next boundary. Advancing before
        // the comparison would make this the same as 1, which is a round of grace.
        assert_eq!(judge_grace(Yielded, 0, 0), Backstop::Stop);
        assert_eq!(judge_grace(Yielded, 0, 1), Backstop::Advanced(1));
    }

    /// The runtime's state — the task block, the object table, the free list — is one
    /// set per task, and a test exercises the initial task's. Rust's harness runs tests
    /// in parallel, so each of these takes the lock first; without it they allocate into
    /// each other's tables and the failure is a segfault in whichever got there second.
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A guard that holds the runtime for one test and hands the initial task's entry
    /// back when the test ends.
    pub(crate) struct Alone(Option<std::sync::MutexGuard<'static, ()>>);

    impl Drop for Alone {
        fn drop(&mut self) {
            // Released while the lock is still held, so the next test finds the entry
            // unowned and `state` can assert that nobody else holds it (ADR-017 rule 1).
            crate::release_for_tests();
            drop(self.0.take());
        }
    }

    /// Hold the runtime for the duration of one test, poisoning and all: a test that
    /// panicked has already reported, and blocking the rest behind it would turn one
    /// failure into five.
    pub(crate) fn alone() -> Alone {
        Alone(Some(
            ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner()),
        ))
    }

    /// Two threads for one task is caught, not tolerated (ADR-017 rule 1).
    ///
    /// The discipline that makes the registry's `Sync` sound is stated in a document and
    /// asserted in debug builds, because Rust cannot express "exclusive access to element
    /// *i* while another thread holds element *j*". An assertion that cannot fail is a
    /// document with extra steps, so this checks that it fails: the entry is claimed
    /// here, and a second thread asking for it panics rather than sharing it.
    #[test]
    #[cfg(debug_assertions)]
    fn a_second_thread_cannot_claim_a_task_another_thread_owns() {
        let _held = alone();
        // Claim it for this thread.
        let mine = std::ptr::from_mut(state());
        // The pointer does not cross the thread boundary -- it cannot, and that it cannot
        // is the type system agreeing with rule 1. What crosses is whether the call
        // returned at all.
        let theirs = std::thread::spawn(|| {
            crate::state();
        });
        let outcome = theirs.join();
        assert!(
            outcome.is_err(),
            "a second thread was handed the entry this one owns"
        );
        // And this thread still has it, unchanged.
        assert_eq!(std::ptr::from_mut(state()), mine);
    }

    /// A descriptor or member table in a `static`, which needs `Sync` it cannot derive:
    /// it holds a raw pointer. Sound here for the same reason the task block is — these
    /// are immutable program data, read and never written.
    struct Shared<T>(T);
    unsafe impl<T> Sync for Shared<T> {}

    /// `Node is record value: int; tail: ref Node; end` — the descriptor `almbe` emits
    /// for it, built here by hand so the walk can be tested without a compiler.
    ///
    /// Self-referential, as a list is: the member's type is the record's own
    /// descriptor, which is why `descriptor_of` reserves its name before its members.
    fn node_descriptor() -> &'static TypeDesc {
        static MEMBERS: Shared<[Member; 2]> = Shared([
            Member {
                word: 0,
                kind: abi::SlotKind::Plain as i32,
                ty: std::ptr::null(),
            },
            Member {
                word: 1,
                kind: abi::SlotKind::Owns as i32,
                ty: &NODE.0,
            },
        ]);
        static NODE: Shared<TypeDesc> = Shared(TypeDesc {
            kind: 1,
            element_bytes: 0,
            // One word of header, two fields.
            units: 3,
            count: 2,
            members: MEMBERS.0.as_ptr(),
        });
        &NODE.0
    }

    /// Releasing the head of a chain frees the whole chain, and says how many [8.4].
    ///
    /// The count is the point: [8.4] prices a release per object, so a walk that stops
    /// at the head would both leak the tail and charge the program too little.
    #[test]
    fn releasing_a_record_frees_what_it_owns_depth_first() {
        let _held = alone();
        let ty: *const TypeDesc = node_descriptor();
        let t = task();
        t.limit = 1024;
        let base = t.live;

        // A chain of three, linked head to tail.
        let mut nodes = [std::ptr::null_mut::<u8>(); 3];
        for n in &mut nodes {
            *n = unsafe { alm_new(ty, 0) };
            assert!(!n.is_null(), "the limit is generous enough");
        }
        assert_eq!(task().live, base + 9, "three nodes of three units each");
        for i in 0..2 {
            unsafe {
                nodes[i]
                    .add(abi::WORD as usize)
                    .cast::<*mut u8>()
                    .write(nodes[i + 1])
            };
        }

        let mut head = nodes[0];
        let freed = unsafe { alm_release(&mut head, ty) };
        assert_eq!(freed, 3, "the head and the two it reaches");
        assert_eq!(task().live, base, "the live size is back where it started");
        assert!(head.is_null(), "release empties its place (ir \u{a7}3.4)");

        // And it is idempotent, which is what lets a statement-end release reach a
        // place an earlier path through the same block already emptied.
        assert_eq!(unsafe { alm_release(&mut head, ty) }, 0);
    }

    /// A fresh object comes back zeroed, so an `int` field reads 0 and a `ref` field
    /// reads `nil` [7.6].
    ///
    /// Nothing else initializes one: the compiler emits the allocation and then the
    /// program's own assignments, so `new(Tree)` followed by `t.left := new(Tree)`
    /// releases whatever `left` holds **before** storing, and what it holds is whatever
    /// the allocator handed back. The reuse is deliberate (abi §11), so the storage is
    /// a released object's, and a stale word there is released as if it were an object:
    /// the first symptom is a misaligned dereference deep in a walk, with no hint that
    /// the allocation was the cause.
    ///
    /// A batch, not one object: the system allocator decides which block to hand back,
    /// so a single allocate-release-allocate need not reuse anything. Thirty-two of the
    /// same shape, all released and all taken again, do -- the test asserts that it saw
    /// reuse, so it cannot pass by never having tried.
    #[test]
    fn a_fresh_object_is_zeroed() {
        let _held = alone();
        let ty: *const TypeDesc = node_descriptor();
        let t = task();
        t.limit = 4096;
        const N: usize = 32;
        const WORDS: usize = 2;

        let mut first = [std::ptr::null_mut::<u8>(); N];
        for p in &mut first {
            *p = unsafe { alm_new(ty, 0) };
            assert!(!p.is_null(), "the limit is generous enough");
            // A pattern in every word, the reference field included. `0x1` is the value
            // that turned up in practice: small enough to be mistaken for a pointer, odd
            // enough to fault the moment a walk adds a field offset to it.
            for w in 0..WORDS {
                unsafe { p.add(w * abi::WORD as usize).cast::<i64>().write(1) };
            }
        }
        // Kept, because `alm_release` empties the place it is given (ir §3.4) and the
        // addresses are what tells reuse from a fresh block further along.
        let were = first;
        // Emptied before the release, because `tail` holds 1 and not an object: the
        // pattern is what a later allocation must not see, not a graph to walk.
        for p in &mut first {
            unsafe { p.add(abi::WORD as usize).cast::<i64>().write(0) };
            unsafe { alm_release(p, ty) };
        }

        let mut again = [std::ptr::null_mut::<u8>(); N];
        for (i, p) in again.iter_mut().enumerate() {
            *p = unsafe { alm_new(ty, 0) };
            assert!(!p.is_null(), "the limit is generous enough");
            for w in 0..WORDS {
                let got = unsafe { p.add(w * abi::WORD as usize).cast::<i64>().read() };
                assert_eq!(got, 0, "word {w} of fresh object {i}");
            }
        }
        let reused = again.iter().filter(|p| were.contains(p)).count();
        assert!(
            reused > 0,
            "at least one block came back, so zeroing was exercised"
        );
        for p in &mut again {
            unsafe { alm_release(p, ty) };
        }
    }

    /// A borrowing member is never released: freeing it would free an object its owner
    /// still holds, which is the worst single mistake available here (abi §4, [7.6]).
    #[test]
    fn a_borrowing_member_is_not_released() {
        let _held = alone();
        static MEMBERS: Shared<[Member; 1]> = Shared([Member {
            word: 0,
            kind: abi::SlotKind::Borrows as i32,
            ty: &PLAIN.0,
        }]);
        static PLAIN: Shared<TypeDesc> = Shared(TypeDesc {
            kind: 0,
            element_bytes: 0,
            units: 1,
            count: 0,
            members: std::ptr::null(),
        });
        static HOLDER: Shared<TypeDesc> = Shared(TypeDesc {
            kind: 1,
            element_bytes: 0,
            units: 2,
            count: 1,
            members: MEMBERS.0.as_ptr(),
        });

        let t = task();
        t.limit = 1024;
        let base = t.live;
        let borrowed = unsafe { alm_new(&PLAIN.0, 0) };
        let holder = unsafe { alm_new(&HOLDER.0, 0) };
        assert!(!borrowed.is_null() && !holder.is_null(), "both allocated");
        unsafe { holder.cast::<*mut u8>().write(borrowed) };

        let mut place = holder;
        assert_eq!(
            unsafe { alm_release(&mut place, &HOLDER.0) },
            1,
            "the holder alone"
        );
        assert_eq!(
            task().live,
            base + 1,
            "what it borrowed is still live, and still the owner's"
        );

        let mut owner = borrowed;
        assert_eq!(unsafe { alm_release(&mut owner, &PLAIN.0) }, 1);
        assert_eq!(task().live, base);
    }

    /// A handle is reused once its object is released, and the generation is what tells
    /// a tap that the occupant changed (abi §11).
    ///
    /// More live objects than `--handles` allows, because `--handles` is not theirs.
    ///
    /// [8.9] spends `--handles` on "open files and sockets per task (9.3, 9.7)", and
    /// [9.3] raises `IOError` when a task exceeds it. The object table was bounded by it
    /// instead, so 1025 live objects were `OutOfMemory` with the memory limit untouched,
    /// and an `open` would have competed with `new` for one allowance. What bounds the
    /// table is `--memory`: every object carries [8.4]'s leading 1, so the units a task
    /// holds are at least the objects it holds.
    #[test]
    fn the_object_table_is_bounded_by_memory_and_not_by_handles() {
        let _held = alone();
        let ty: *const TypeDesc = node_descriptor();
        let t = task();
        t.limit = 1 << 20;
        let before = t.live;

        let many = option("handles") as usize + 100;
        let mut held: Vec<*mut u8> = Vec::with_capacity(many);
        for _ in 0..many {
            let object = unsafe { alm_new(ty, 0) };
            assert!(
                !object.is_null(),
                "a live object past `--handles` with memory to spare"
            );
            held.push(object);
        }
        assert!(
            task().live - before >= many as i64,
            "every object costs at least its header unit, which is what bounds the table"
        );

        for object in held {
            let mut place = object;
            unsafe { alm_release(&mut place, ty) };
        }
        assert_eq!(task().live, before);
    }

    /// Without reuse the table grows by one per allocation ever made, while the live
    /// size stays flat — and no handle ever has two occupants, so the generation is
    /// never what answers the question.
    #[test]
    fn a_released_handle_is_reused_and_its_generation_moves_on() {
        let _held = alone();
        let ty: *const TypeDesc = node_descriptor();
        let t = task();
        t.limit = 1024;

        let first = unsafe { alm_new(ty, 0) };
        assert!(!first.is_null());
        let before = unsafe { alm_tap(first) };
        let handle = before >> abi::object::GENERATION_BITS;

        let mut place = first;
        assert_eq!(unsafe { alm_release(&mut place, ty) }, 1);

        let second = unsafe { alm_new(ty, 0) };
        let after = unsafe { alm_tap(second) };
        assert_eq!(
            after >> abi::object::GENERATION_BITS,
            handle,
            "the released handle came back"
        );
        assert_ne!(before, after, "and names a different occupant");

        // The older tap is stale, and nothing but the generation says so: the handle is
        // occupied again and its payload is not null.
        assert!(alm_deref(before).is_null(), "the old tap is stale");
        assert_eq!(
            task().inflight,
            alm_core::Predefined::StaleTap.index() as i32
        );
        assert_eq!(alm_deref(after), second, "the new one is not");

        task().inflight = -1;
        let mut place = second;
        assert_eq!(unsafe { alm_release(&mut place, ty) }, 1);
    }

    /// A tap of `nil` is 0, and 0 dereferences to null without raising: that is
    /// `NilReference`'s question, not `StaleTap`'s (abi §11).
    #[test]
    fn the_tap_of_nil_is_zero_and_raises_nothing() {
        let _held = alone();
        task().inflight = -1;
        assert_eq!(unsafe { alm_tap(std::ptr::null()) }, 0);
        assert!(alm_deref(0).is_null());
        assert_eq!(task().inflight, -1, "no exception for a nil tap");
    }

    /// [8.4] counts a `byte` as an eighth of a unit, rounded up; a word element as one.
    #[test]
    fn an_arrays_shape_follows_the_unit_table() {
        let _held = alone();
        static BYTES: Shared<TypeDesc> = Shared(TypeDesc {
            kind: 0,
            element_bytes: 1,
            units: 0,
            count: 0,
            members: std::ptr::null(),
        });
        static WORDS: Shared<TypeDesc> = Shared(TypeDesc {
            kind: 0,
            element_bytes: 4,
            units: 0,
            count: 0,
            members: std::ptr::null(),
        });
        // 1000 bytes: 1000 bytes of storage, and 1 + 125 units.
        assert_eq!(unsafe { shape(&BYTES.0, 1000) }, (1000, 126));
        // Not a multiple of eight: rounded up, so no length is free.
        assert_eq!(unsafe { shape(&BYTES.0, 1) }, (1, 2));
        // A `char` is four bytes of storage and a whole unit.
        assert_eq!(unsafe { shape(&WORDS.0, 10) }, (40, 11));
        // An element worth more than a unit: "`ref array of T`: 1 + n × size(T)" [8.4].
        // The descriptor carries the element's units because the length is not in the
        // type; assuming 1 priced an array of three-unit records as an array of words
        // and put the live size at odds with the charge the compiler had emitted.
        static RECORDS: Shared<TypeDesc> = Shared(TypeDesc {
            kind: 0,
            element_bytes: 24,
            units: 3,
            count: 0,
            members: std::ptr::null(),
        });
        assert_eq!(unsafe { shape(&RECORDS.0, 4) }, (96, 13));
    }

    /// Releasing a `ref array` whose elements own references frees every element, by the
    /// descriptor's one-row element table (abi §13 kind 2).
    ///
    /// The length is read from the object's own prefix, which is the only place it is:
    /// the descriptor describes the *type*, and the type does not carry a length. The
    /// count is the assertion, for the reason [8.4] gives — a walk that frees the array
    /// and not its elements both leaks and charges the program too little, and nothing
    /// about the program's answer says so.
    #[test]
    fn releasing_an_array_of_owners_frees_every_element() {
        let _held = alone();
        // Leaked rather than `static`, because the element row names the node
        // descriptor, which a `static` initializer cannot: a program's descriptors are
        // immutable data `almbe` emits as globals, and this builds the same thing at
        // run time. Leaked, not stack, so the pointers outlive the call.
        let node: *const TypeDesc = node_descriptor();
        let element: &'static [Member; 1] = Box::leak(Box::new([Member {
            word: 0,
            kind: abi::SlotKind::Owns as i32,
            ty: node,
        }]));
        // `ref array of ref Node`: one word an element, one unit an element -- the
        // objects the elements reach are counted when they are allocated, not here.
        let array_ty: &'static TypeDesc = Box::leak(Box::new(TypeDesc {
            kind: 2,
            element_bytes: abi::WORD as i32,
            units: 1,
            count: 1,
            members: element.as_ptr(),
        }));

        let t = task();
        t.limit = 1024;
        let base = t.live;

        const N: i64 = 3;
        let array = unsafe { alm_new(array_ty, N) };
        assert!(!array.is_null(), "the limit is generous enough");
        for i in 0..N as usize {
            let child = unsafe { alm_new(node, 0) };
            assert!(!child.is_null());
            unsafe {
                array
                    .add(i * abi::WORD as usize)
                    .cast::<*mut u8>()
                    .write(child)
            };
        }
        assert_eq!(
            task().live,
            base + 4 + 9,
            "the array is 1 + 3 units, each node 3"
        );

        let mut place = array;
        let freed = unsafe { alm_release(&mut place, array_ty) };
        assert_eq!(freed, 4, "the array and the three it reaches");
        assert_eq!(task().live, base, "the live size is back where it started");
        assert!(place.is_null(), "release empties its place (ir §3.4)");
    }

    // -- Rounds [8.3] ----------------------------------------------------------

    /// The round counter is program-wide and monotone, and the harness runs these in one
    /// process, so a test reads it before and after rather than against an absolute.
    /// `FIRST_ROUND` is what pins the "starting at 1" itself.
    #[test]
    fn the_first_round_is_numbered_one() {
        assert_eq!(sched::FIRST_ROUND, 1, "[8.3]: rounds start at 1");
        let _held = alone();
        assert!(
            sched::round() >= sched::FIRST_ROUND,
            "the round never goes backwards"
        );
    }

    /// `sync()` "stops the caller for the rest of the round. It stays runnable and
    /// resumes in the next round" [8.3] — so a yield with budget to spare still ends a
    /// round, and the refresh caps the balance at `N` rather than adding to it.
    #[test]
    fn a_yield_with_budget_to_spare_advances_exactly_one_round() {
        let _held = alone();
        let n = option("steps").max(1);
        let t = task();
        t.steps = n / 2;
        let before = sched::round();
        park();
        assert_eq!(sched::round(), before + 1, "one boundary crossed");
        assert_eq!(t.steps, n, "the refresh adds `N` and caps at `N` [8.4]");
    }

    /// [8.4]'s own worked example, counted in rounds: "with a full budget `N`, an
    /// operation costing 2.5 `N` leaves -1.5 `N`; the next round's refresh gives -0.5 `N`
    /// and the task stays idle; the round after that it runs with 0.5 `N`."
    ///
    /// Two boundaries, not one and not three. A runtime that assigned `N` outright would
    /// advance one round and forgive the debt; one that looped a refresh per call would
    /// advance by however often something happened to call it.
    #[test]
    fn a_debt_of_one_and_a_half_budgets_costs_two_rounds() {
        let _held = alone();
        let n = option("steps").max(1);
        let t = task();
        t.steps = n - 5 * n / 2;
        let before = sched::round();
        park();
        assert_eq!(
            sched::round(),
            before + 2,
            "the task is idle through one whole round"
        );
        assert_eq!(t.steps, n / 2, "and runs with half a budget");
    }

    /// A debt of many budgets is paid one round at a time and never forgiven [8.4]: the
    /// rounds crossed are the rounds the task spends idle, so the number is the debt.
    #[test]
    fn a_large_debt_costs_proportionally_many_rounds() {
        let _held = alone();
        let n = option("steps").max(1);
        let t = task();
        t.steps = -10 * n;
        let before = sched::round();
        park();
        assert_eq!(
            sched::round(),
            before + 11,
            "ten budgets of debt, then one to run in"
        );
        assert_eq!(t.steps, n, "the eleventh refresh is the one it runs on");
    }
}
