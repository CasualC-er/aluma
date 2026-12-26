# ADR-017: One `TaskState` per task, owned by the runtime, reached by a thread-local pointer

Status: accepted. Plan reference: D9 (ADR-009).

## Context

ADR-009 settled the scheduler: one OS thread per task, with a barrier at the round
boundary, because [8.7.1] guarantees "no memory that can change is reachable from two
tasks" and so program data needs no locks. It also set a constraint for this phase:
"design `almrt`'s task representation so that the swap [to green threads] is contained in
one module."

Phases 2 to 5 built the runtime around the *absence* of that scheduler. Every piece of
per-task state is a `static` with `unsafe impl Sync` and a comment saying it is sound "by
the single-thread invariant of the sequential runtime":

| `static` | What it is | Whose |
|---|---|---|
| `TASK` | the task block of abi §2, which compiled code reads and writes | per task |
| `OBJECTS`, `FREE` | the object table and its free list (abi §11) | per task — [8.1] gives each task its own heap |
| `FILES`, `OPENED` | the file table of abi §12.3 | per task — [9.3]: "A `File` belongs to one task" |
| `RECORD` | the report record captured at a raise (ir §6.3) | per task |
| `ROUND` | the round number [8.3] | program-wide |

With more than one thread each of the first four is a data race, and `ROUND` becomes
state that only the boundary may write.

Two shapes were available.

**A. `thread_local!`.** Each thread holds its own copy. Simple, and `alm_task()` can
return the address of a `#[thread_local]` static.

**B. The runtime owns one `TaskState` per task; each thread holds a pointer to its own.**

## Decision

Shape B. One heap-allocated `TaskState` per task, owned by a program-wide registry. A
thread reaches its own through a thread-local pointer, set once when the thread starts.

## Reasons

- **The boundary reads every task's state.** [8.3]'s ten steps are a single-threaded phase
  that writes buffered output "in task-number order" (step 1), discards the queues of
  tasks that ended (step 3), numbers new tasks (step 4), appends messages to *receivers'*
  queues (step 5), checks the memory growth of steps 3, 5 and 6 against each task's limit
  (step 6), and handles the failures of tasks that ended (step 8). Not one of those is a
  task acting on itself. Under shape A every one of them needs a thread to be alive and
  cooperating to reach its own TLS, which is exactly what a task that has *ended* is not.
- **A task's state outlives its thread.** [8.1]: "Its heap is released at the end of the
  round in which it ends", and [8.6] makes the failure of an ended task the parent's
  pending failure, handled at step 8 of a boundary the thread is no longer at. TLS is
  destroyed at thread exit, which is the wrong moment.
- **ADR-009's containment.** With the state in a registry and the thread holding only a
  pointer, what a green-thread swap replaces is where the thread comes from, not what a
  task *is*. Under shape A the representation is the thread.
- **The task block must have a stable address.** abi §2 hands compiled code a pointer from
  `alm_task()` and that code then reads and writes fields by offset, possibly caching the
  pointer across calls. A `Box<TaskState>` gives a fixed address for the task's whole
  life; a `thread_local!` with a lazy initializer and a destructor does not promise one
  past TLS teardown.

## The access discipline

Rust cannot express "exclusive access to element *i* while another thread holds element
*j*" without `unsafe`, so the rule is stated here and asserted in debug builds rather than
proved by a type:

1. **Between boundaries**, a task touches only its own `TaskState`, reached through the
   thread-local pointer. This is [8.7.1] restated: nothing else is reachable.
2. **At a boundary**, every task is parked at the barrier and one thread runs the ten
   steps. That thread may touch every `TaskState`, and no other thread touches any.
3. The registry itself — the vector of slots — is only grown at step 4 of a boundary,
   when every task is parked. A thread that is running never touches the vector, so no
   push can race a read of it.

The `Box<TaskState>` is for a second reason, and the two were once conflated here: pushing
to a `Vec<TaskState>` reallocates and *moves every element*, and abi §2 lets compiled code
keep the task-block pointer `alm_task` gave it. The indirection keeps that address stable
no matter when the vector grows; rule 3 is about the vector itself, not about addresses.

Rule 3 is also why a `spawn` cannot put its task in the registry. It **reserves a slot** —
an atomic counter — and step 4 is what fills it. The handle a `spawn` returns therefore
names the slot and not the task's number: the slot is whichever thread reached the counter
first, while [8.1] orders numbers "by the creator's number and then by creation order",
computed at the boundary by sorting. Nothing may read one for the other, which is why step
1 of [8.3] sorts by number.

Debug builds assert rule 1 by recording, in each `TaskState`, the thread that owns it, and
checking it on every access that is not inside the boundary phase.

The flag those assertions read — "the boundary phase is running" — must not live under the
lock the boundary holds. The ten steps run with the gate locked, and a step that reaches
every `TaskState` is exactly a step that trips the assertion, so a flag stored in the gate
would have the assertion re-lock a `Mutex` its own thread already holds. That is a
deadlock, and a deadlock only debug builds reach is worse than no assertion at all. The
flag is therefore an atomic beside the gate rather than a field of it.

## Consequences

- `task()` becomes a lookup through the thread-local pointer rather than a cast of a
  `static`. It stays the single accessor, so the change is contained.
- The heap, the file table and the report record move into `TaskState` and their modules
  reach them through it. Their `unsafe impl Sync` blocks go away with the `static`s.
- The round counter stays program-wide and moves into the gate, where step 10 is the only
  writer. Nothing outside the boundary can advance it, which is what lets every task agree
  on which round it is in.
- The sequential case — one task, which is every program before this phase — is the
  registry with one entry. The whole existing corpus must pass unchanged across the move,
  which is the evidence that the refactor is behaviour-preserving.
- A slot outlives the state in it, and carries a generation, so that a handle to a task
  that has ended still answers (abi §12.4). A task's heap goes at the end of the round in
  which it ends [8.1]; `ended(h)` and `failed(h)` must not [8.10].
- A thread started during the ten steps would be a task running inside the single-threaded
  phase, which is rule 2 broken. Step 4 therefore records the threads to start and whoever
  crossed starts them after releasing the gate — which is also where [8.1] puts them: "The
  new task starts in the round after the one in which it was spawned."
- A task whose body has returned must leave the party before it stops arriving at the gate,
  or every other task waits for it for ever. Lowering the count can satisfy the gate on its
  own, so ending a round has two callers, not one.
