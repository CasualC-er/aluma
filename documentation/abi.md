# The Alúma runtime ABI

Normative for `almbe` (which emits code against it) and `almrt` (which implements it).
`alm-core::abi` holds the constants both read, so neither can drift from this document
without a test failing.

Target: x86-64 Linux, System V, as ADR-001 fixes. Section numbers in brackets are
`language_reference.md`; `ir.md` sections are written `ir §4`.

## 1. What the ABI has to carry, and why

Four requirements from the specification shape all of it. Nothing here is a performance
choice; each piece exists because something in [7]–[8] is observable.

1. **Release is compiler-emitted, and exact.** ADR-004 removed the collector, so the
   frame's owners are released on every exit path in slot order (ir §4). Nothing walks
   the stack conservatively, and nothing may be released twice.
2. **Live size is observable.** [8.5.1] raises `OutOfMemory` "exactly when, immediately
   after an allocation, the live size would exceed the limit", so the runtime keeps a
   running count and the frame's own storage is part of it.
3. **The step budget decides scheduling.** [8.4] charges by the table and stops a task
   "when the budget reaches zero", so the counter is read and written at every charge
   site and a yield can follow any of them.
4. **A report names source.** [7.5] prints the failing expression's text and the call
   chain, and ADR-006 requires the chain to be captured *at the raise*, before any frame
   is popped — so a live frame must be able to say which procedure it is and which site
   it is at.

## 2. The task block

One per task, including pseudo-task 0 [4.2]. `almrt` allocates it; generated code
reaches it through a thread-local, loaded once per procedure and kept in a register.

| Offset | Field | Type | Meaning |
|---|---|---|---|
| 0 | `steps` | `i64` | the step balance, signed: [8.4] lets it go negative |
| 8 | `frames` | `ptr` | the innermost live frame, or null |
| 16 | `live` | `i64` | live size in units [8.5.1] |
| 24 | `limit` | `i64` | the memory limit in units, from `--memory` |
| 32 | `depth` | `i64` | frames entered, against `--depth` [8.9] |
| 40 | `number` | `i64` | the task number [8.6], 0 for an initializer |
| 48 | `flags` | `i64` | bit 0 closing [8.11], bit 1 strict steps [8.4], bit 2 teardown [8.11] |
| 56 | `inflight` | `i32` | the exception now in flight, §6.1; four bytes of padding follow |

`steps` is first because it is touched most: once per charge site, which is more often
than everything else combined.

**`inflight` is a field and not an entry point** because the handler dispatch of §6.1
reads it on the failure path of *nearly every instruction* — a selector, an arithmetic
operation, an allocation, a call. A call there would be a call LLVM cannot see through,
on a path that is otherwise a load and a compare. It holds the id of §6.1 and is
meaningful only while a status of 1 is propagating; the rest of the report record stays
with the runtime, which is the only thing that reads it.

**The balance is signed and the test is `<= 0`.** [8.4]: "an operation cannot be
interrupted: if it costs more than the budget left, it completes and the balance goes
negative". So a charge subtracts unconditionally and *then* tests, and an unsigned
counter would wrap into an enormous positive balance at exactly the moment the task
should stop.

## 3. Frames

A frame is an `alloca` in the procedure's entry block, pushed on `task.frames` at entry
and popped on every exit path:

```
{ ptr prev, ptr desc, i32 site, i32 pad, [W x i64] words }
```

- `prev` — the caller's frame, so the chain of ir §6.3 is a linked list walk.
- `desc` — a static descriptor, §4.
- `site` — the index of the site currently being evaluated, updated before any operation
  that can raise. This is what makes the report name the failing expression [7.5] rather
  than the procedure as a whole. **`alm_enter` sets it to -1**, meaning "no site yet", and
  the report omits the `evaluating:` line for a negative site. Zero is a perfectly good
  site index, so a zeroed frame would name whichever expression happens to be site 0: a
  step charge carries no site (ir §3.8), so an `OutOfSteps` under `--strict-steps` reached
  a frame that had evaluated nothing yet and reported `evaluating: 0` -- the *literal* 0,
  from a program whose first statement was `head := 0`. A wrong expression is worse than
  none, so the sentinel is set where every frame passes through rather than left to each
  backend's prologue.
- `words` — the slots, laid out by the descriptor.

**Why a struct on the stack and not just an `alloca` per slot.** The release walk and the
report chain both need to find the slots of a frame they did not compile, from a pointer
alone. Separate `alloca`s have no relationship a descriptor could describe.

**Ordering.** A store to a slot must be ordered before any call that can release, raise
or yield, because all three may read the frame. §7 states what that costs in attributes.

### 3.1 Slots and words

A slot occupies one or more words, given by the descriptor:

| Slot type | Words |
|---|---|
| `int`, `byte`, `bool`, `char`, any `ref`, any `tap` | 1 |
| `fixed(p, s)` | 1 (a pointer to the decimal, which is heap-allocated) |
| a record | 1 per field, recursively |
| `array [n] of T` | `n` × the words of `T` |

This is deliberately *not* [8.4]'s unit table. The unit table prices the program and is
normative for `OutOfMemory`; the word count describes the machine. They agree for the
one-word types and diverge for `byte`, which [8.4] counts as ⅛ of a unit inside an array
and which gets a whole word in a frame slot. Conflating them would make a *layout* choice
observable through the memory limit.

A `byte` **occupies** a word in a slot and is **accessed** as one byte everywhere: the
load is `i8` zero-extended to `i64` and the store is `i64` truncated to `i8`, in a slot, a
field and an array element alike. The width cannot depend on where the byte lives, because
§5 hands a callee a pointer to the caller's *place* and one `proc bump(p: byte)` is called
both with a byte variable and with `buf[0]`. A callee cannot know which, so a width chosen
per location is wrong for one of them: while a slot was a word and an element a byte,
`bump(buf[0])` read the three bytes of a three-byte array as one integer and a store would
have written seven bytes past the element. [7.3]'s "the operation is carried out on `int`
values" is what makes the extension free of consequence, and `ByteCheck` is what makes the
truncation so.

A `tap` is one word: a slot index and a generation, packed. The generation is in the
object *table* and not the object, because a released object's storage is exactly what the
next allocation reuses — see §11 — so a tap costs nothing extra in the frame ([8.4] gives
it one unit).

## 4. Procedure descriptors

Static, emitted once per procedure, in a read-only section:

```
{ ptr module, ptr name, i32 words, i32 slots, ptr slot_map, ptr sites }
```

`slot_map` is an array of `{ i32 word, i32 kind }`, one per slot, and `kind` is:

| Kind | Meaning for the release walk |
|---|---|
| 0 | holds no references — skipped |
| 1 | an owning reference — released, then the word zeroed |
| 2 | a borrow or a tap — never released (ir §4, [7.2], [7.6]) |
| 3 | an aggregate containing references — walked by its own type descriptor |
| 4 | a `view of R` word — not released, and *noticed* by the copy walk ([8.12], §12.5) |

Kind 4 is plain storage as far as the release walk is concerned: a view word owns nothing
and freeing it would mean nothing. It exists for the **copy** walk, which has to tell a view
word from an `int` so that [8.12] clause (d) can record the receiving task as a holder of
the view. A release that treated it as kind 0 and a copy that treated it as kind 4 are both
right; one number serves both because the walks read the same rows.

Kinds 1 and 2 are distinct and must stay distinct: releasing a borrow frees the caller's
object, which is the single worst thing this ABI could get wrong. The IR's slot map
already carries the distinction (`Slot::owns`, `Slot::borrows`), and the verifier checks
that a parameter never owns.

`sites` is the site table of ir §6: **`{ ptr text }` per entry**, `text` being the
snippet [7.5] prints.

No line and no column. ir §6.1 is explicit that a span cannot satisfy [7.5] — it resolves
only against a source file that is absent when the program runs and whose host path
ADR-008 forbids recording — which is why the snippet *text* is carried at all. A line
number beside it would be a second coordinate system, derivable from nothing the artifact
holds, and the report format of [7.5] has no field to print it in.

## 5. Calling convention

Every Alúma procedure compiles to:

```llvm
define i32 @alm.<module>.<name>(ptr %out, ptr %p0, ptr %p1, ...)
```

- **The return value is a status**, never the result. §6.
- **`%out`** points to the caller's destination place, or is null when the procedure has
  no result. The callee stores through it; `ret v` in the IR is a copy to `%out`
  followed by the frame's release and a `ret`.
- **Every parameter is a pointer to a place.** [7.2] makes a variable argument a true
  alias whose writes are visible in program order, so passing a copy would be wrong for
  every `var` parameter and passing a pointer is the only faithful encoding. A
  non-variable argument points to the caller's temporary, which is what [7.2] says it is.

**Names are mangled as `alm.<module>.<name>`** with no type encoding: Alúma has no
overloading — [4.1] gives one declaration per name per module — so the name is already
unique, and a mangling scheme would be a second thing the two compilers must agree on
byte for byte.

**A procedure parameter needs no exception to the rule above.** It is a pointer to a place
holding a code address, like every other argument: the caller puts the address in a
temporary and passes that temporary's address, and the callee reads the address with the
two loads any parameter takes. [7.2] makes it second-class — "it cannot be assigned or
stored" — and that is a rule about the *source* language, enforced by `almc0`, not a
different convention here. A call through one is an indirect call with exactly the signature
of §5; the IR's `proc` type records the shape so the call can be checked before it is
emitted (`ir.md` §3.5).

## 6. Status, and exceptions by branch

The status an Alúma procedure returns:

| Value | Meaning |
|---|---|
| 0 | returned normally |
| 1 | an exception is in flight |

Nothing richer, because the exception's *identity* is not in the status: it is in the
task's in-flight record, which ADR-006 requires anyway for the report. A status wide
enough to name the exception would duplicate that, and two places to read the identity
from is one more than can be kept in step.

Every call that can raise is followed by a test of the status and a branch — to the
innermost open handler of ir §3.6, or, when there is none, to the frame's exit path,
which runs the deferred calls in reverse [5.1] and releases the owners before returning
status 1 to *its* caller. There is no `invoke`, no landing pad, no personality function
(ADR-006).

**One step per frame unwound.** [8.4] charges it, and the exit path is where it is
charged: the explicit unwinder is the only thing that can count frames, which is the
first reason ADR-006 gives for not using LLVM's.

### 6.1 Exception ids

An exception is an `i32` at run time, because that is all a handler needs to compare and
all a status of 1 needs to carry. The numbering is **program-wide and canonical**:

1. the predefined exceptions, in the order of [7.5]'s table, counted from 0;
2. then each module's declared exceptions [4.1], in module order — the `share`-init
   traversal of [4.2], which the artifact already fixes (ADR-008) — and within a module
   in declaration order.

Canonical because the number is in the generated code on both sides: `alm_raise` takes
it, and every handler dispatch compares against it. Two compilers that numbered
differently would produce artifacts that pass the fixpoint test's own comparison and
still disagree about which handler runs.

The *names* are not in the numbering. They are in the per-module table of ir §6.1, which
the report reads, and nothing on the dispatch path needs them.

**The declared exceptions' names are emitted as data.** [7.5] writes a declared
exception with its module name (`IntList::Empty`) and a predefined one without, so the
report needs the names at run time while the handler comparison needs only the id.
`almbe` emits them in two globals, and `almrt` reads them the way it reads the options
section (§9):

```llvm
@alm_exception_count = constant i64 2
@alm_exceptions = constant [2 x ptr] [ptr @.s.0, ptr @.s.1]
```

Indexed by `id - 23`, the count of predefined exceptions: the first 23 names are [7.5]'s
own table, which the runtime already holds, and repeating them in the artifact would be
two lists to keep in step. A program that declares none emits a count of 0 and no array.

### 6.2 Handler dispatch

A `try` region is not a run-time object: `tryenter` and `tryleave` emit **nothing**. ir
§3.6 says the open-region stack is a static property of each block, and §8.5 of that
document proves it is the same on every path to a block, so the region a failure belongs
to is known where the failure is emitted and needs no push at run time.

What is emitted is **one dispatch block per region**, shared by every failure site inside
it, rather than a handler search per site. Nearly every instruction can fail (ir §3.6),
so a per-site search would be the bulk of the program. A dispatch block is:

- load `inflight`;
- for each handler of the region, in source order, compare against each exception it
  names and branch to it on a match. A handler that names none — [5.2]'s nameless
  handler, which must be last — is an unconditional branch;
- if none matched, branch to the dispatch block of the **enclosing** region, and if there
  is none, to the frame's exit path with status 1.

The outward chain is static for the same reason: regions nest, so a region's enclosing
region is a property of the procedure, not of the path taken to it.

**A handler body runs outside its own region**, so a failure inside a handler dispatches
to the enclosing region, never back to itself. A bare `raise` — `reraise` — is therefore
a *branch and nothing else*: the exception is already in flight and [5.1] keeps the
original report record (A-003), so emitting a fresh raise there would replace the record
the amendment exists to preserve.

## 7. Entry points

`almrt` exports these; nothing else is called by generated code.

| Symbol | Signature | Purpose |
|---|---|---|
| `alm_task` | `() -> ptr` | the current task block |
| `alm_inbox` | `() -> i64` | this task's own inbox word (§12.4); only `alm_start` calls it |
| `alm_enter` | `(ptr frame) -> i32` | push a frame; `StackOverflow` past `--depth` |
| `alm_leave` | `(ptr frame) -> void` | pop a frame and uncount its storage |
| `alm_charge` | `(i64 steps) -> i32` | subtract and test; a **status** [8.4] |
| `alm_charge_quiet` | `(i64 steps) -> void` | subtract only: never raises, never parks |
| `alm_new` | `(ptr type, i64 n) -> ptr` | allocate, payload zeroed; `n` is the length, 0 for a record |
| `alm_release` | `(ptr place, ptr type) -> i64` | release a graph, returning objects freed |
| `alm_release_inline` | `(ptr place, ptr type) -> i64` | release the references **inside** storage the caller already holds; the storage itself is not freed |
| `alm_raise` | `(i32 exception, ptr module, ptr name) -> void` | capture the record, set in flight |
| `alm_report` | `() -> void` | write the [7.5] report for the in-flight exception |
| `alm_share_init` | `(ptr init, ptr global, ptr ty) -> i32` | run one `share` initializer under the pseudo-task's limits and seal its result into the shared region [4.2] |
| `alm_tap` | `(ptr payload) -> i64` | the tap word for a reference: `(handle << 32) | generation` |
| `alm_deref` | `(i64 tap) -> ptr` | the payload a tap names, or null having raised `StaleTap` |
| `alm_dec_literal` | `(ptr digits, i64 scale, i64 negative) -> ptr` | a `fixed` constant from its text |
| `alm_dec_copy` | `(ptr a) -> ptr` | a fresh decimal with the same value |
| `alm_dec_limbs` | `(ptr a) -> i64` | the limb count [8.4] prices by |
| `alm_dec_arith` | `(i32 op, ptr a, ptr b) -> ptr` | exact `+`, `-`, `*` |
| `alm_dec_neg` | `(ptr a) -> ptr` | negation |
| `alm_dec_cmp` | `(ptr a, ptr b) -> i64` | -1, 0 or 1 by value |
| `alm_dec_div` | `(ptr out, ptr a, ptr b, i64 scale, i64 mode, i64 rounded) -> i32` | division [7.4] |
| `alm_dec_rescale` | `(ptr out, ptr a, i64 scale, i64 mode, i64 rounded) -> i32` | `rescale` [7.4] |
| `alm_dec_fits` | `(ptr a, i64 precision, i64 scale) -> i32` | the range check at an assignment |
| `alm_dec_scale` | `(ptr a) -> i64` | the scale of a stored decimal |
| `alm_dec_to_int` | `(ptr out, ptr a) -> i32` | a scale-0 decimal as an `int` word, or `Overflow` [7.4] |

**Bit 2, teardown**, is written by generated code and read by the runtime, which is the
opposite direction from the other two. It is set around the whole deferred-call sequence of
any procedure that has one, and cleared after it. The runtime raises `Closed` at an
interruption point only when bit 0 is set and bit 2 is clear, because [8.11] says "an
interruption point inside a deferred call never raises `Closed`, so clean-up can block" --
and a closing task whose clean-up blocks would otherwise raise `Closed` inside its own
clean-up, for ever.

**`alm.std.endChildren()`** `(ptr) -> i32` is emitted immediately before that sequence, and
nothing but the backend emits it. [8.11] step 4 runs "the deferred calls of the task body
last, after everything the task started has ended", and a body's deferred calls are emitted
inline at its `ret`, so nothing outside the body can run them later: the wait has to be
inside the teardown, before they start. The runtime returns at once unless the frame is the
task's outermost, which it judges by `depth == 1`. It raises nothing.

**The frame keeps its own copy of `inflight` across its deferred calls.** [5.1] has a
procedure exit "with the exception from the last call that failed, in place of any exception
already on its way out", and the task block holds one `inflight` field: a deferred call that
raises and *catches* its own exception overwrites it and leaves nothing to restore. So the
generated teardown saves the field before the sequence, overwrites the copy from any
deferred call that returns `RAISED`, and stores the copy back at the end. Without it a
`try ... catch` inside a deferred call changes the identity of the exception the frame is
unwinding with, and a handler two frames away catches something that was already handled.

**`alm_charge_quiet` is for a frame's teardown**: the frame-unwind row, the deferred
calls and the owner releases of either exit. [8.4]'s "an operation cannot be interrupted"
covers the exit, so the balance simply goes negative and the task stops at its next
ordinary charge -- in the caller, or in whatever runs after the handler.

It is a separate entry point rather than `alm_charge` with the status dropped, because
dropping the status is not enough. Under `--strict-steps` the charge *raises*, and a raise
during teardown does two wrong things: it replaces the exception in flight, and -- while
the status was also tested -- it branched back into the block doing the dismantling, since
`fail_label` answers `unwind` whenever no region is open and neither exit is inside one.
The frame was then charged for unwinding twice and every deferred call ran a second time,
because the `recorded` flag is a record of what to run and not of what has run. A program
that raised `IndexRange` reported `OutOfSteps` against the right expression.

**`alm_charge` returns a status, and parks by itself.** The two things a spent budget can
mean are not alike. Parking is "not an interruption point" [8.4] — the task simply does
not run until a refresh — so there is nothing for generated code to observe and nothing
for it to branch on, and the runtime does it inside the charge. `--strict-steps` *is*
observable: "a task whose balance has reached zero or below raises `OutOfSteps` at the
next step it is charged, instead of being stopped", so the charge raises and the caller
takes the failure edge like it does after any other call.

It returned a park flag until this was tested: generated code called `alm_yield`, which
raised under `--strict-steps` and returned `void`, so the exception was recorded and
control carried on as though nothing had happened. A `--strict-steps` program with a
budget of sixty steps ran for two minutes. Either the charge carries the status or the
option does nothing.

`alm_yield` itself is gone. It was kept past that fix on the grounds that `sync()` and
[8.3]'s blocking calls would need it, and they do not: `sync` is a library procedure [9]
and so follows §12's convention like any other — `alm.std.sync`, with a status out — which
is the whole point of that convention. An entry point and a library procedure for the same
act would be two ways to park, and generated code would have to know which name belongs to
which, exactly the second calling convention §12 exists to avoid.

Either way the balance goes negative and stays negative: "an operation cannot be
interrupted: if it costs more than the budget left, it completes and the balance goes
negative". A refresh therefore **adds** `N` and caps at `N`, and a balance still below
zero means another round — [8.4] works the arithmetic through ("an operation costing 2.5
`N` leaves -1.5 `N`; the next round's refresh gives -0.5 `N` and the task stays idle").
Assigning `N` outright would forgive a debt the reference says "is kept without a bound".

One place does **not** test the status: the per-frame charge on the unwind path (§12.2).

**`alm_tap` and `alm_deref` are a pair, and both are calls rather than inline code.**
§11 makes a tap one word rather than a pointer, so taking one reads the handle out of the
object's prefix and the generation out of the table, and reaching through one is a table
lookup and a compare — the one step [8.4] charges for reaching through a tap. Inlining
either would commit the generated code to the table's layout, which is runtime
bookkeeping and outside live size, and `almbe` would then have to be rebuilt whenever the
runtime's bookkeeping changed. `alm_deref` answers null having already raised, for the
same reason `alm_new` does: its result is the object, so it has no status to return.

**`alm_release_inline` exists because a record is where it is written.** A local whose
type is a record holding references is not a reference: the frame slot *is* the record,
with no object and no prefix in front of it, so `alm_release` -- which reads the prefix of
the object a place points at -- cannot be used on one. It is the entry point for slot kind
3 of §4, and the counterpart of the kind-3 arm of the frame walk in §12.2, which is why
the exception path already released such a slot correctly while the return path did not.

**`alm_release` returns a count** because [8.4] prices a release per object and the count
is not known until the walk is done; the charge before it is a `chargedyn`, and this is
what makes its cost concrete.

## 8. LLVM attributes

The subset of attribute rules that are *correctness*, not optimisation. Each of these was
a way to make an observable behaviour disappear.

- **Nothing that can raise, release or yield is `readnone`, `readonly` or
  `willreturn`.** All three read or write the task block, and `willreturn` on a procedure
  that can park is simply false.
- **No `speculatable` on anything with a site update.** Hoisting the store to `frame.site`
  past a check changes which expression a report names [7.5].
- **The step counter is not hoisted out of a loop.** [8.4] charges "each time" a condition
  is evaluated, and a hoisted counter charges once. The load and store are kept in place
  by the task block being reachable through a pointer the optimiser cannot prove private.
- **Frame stores are ordered before any call that can release.** The release walk reads
  the slots, so a store sunk past the call releases the wrong graph.
- **`alm_charge` and `alm_release` are not `nounwind`-plus-`readnone`.** They are
  `nounwind` — nothing unwinds in this design — but they write the task block.

The `-O0`-vs-`-O2` differential (ADR-013.2) is what checks this list, and the two
pipelines are expected to produce *identical output* for every corpus program, since
[8.7.2] makes the language deterministic given the same outside events.

## 9. The options section

[8.9]'s options are fixed when the program is compiled, not when it runs: "the generated
program takes no switch of its own". They are part of the program's identity [8.4], so a
build with a different step budget is a different program, and the fixpoint test compares
them. `almbe` therefore emits them as a data section and `almrt` reads its limits there.

```
@alm_options = constant { i64, i64, ... }
```

in this order, every field an `i64`:

| Index | Field | From |
|---|---|---|
| 0 | `steps` | `--steps` [8.4] |
| 1 | `strict_steps` | `--strict-steps`, 0 or 1 [8.4] |
| 2 | `memory` | `--memory` [8.5] |
| 3 | `tasks` | `--tasks` [8.1] |
| 4 | `total_memory` | `--total-memory` [8.1] |
| 5 | `depth` | `--depth` [8.5.2] |
| 6 | `init_steps` | `--init-steps` [4.2] |
| 7 | `init_memory` | `--init-memory` [4.2] |
| 8 | `shared_memory` | `--shared-memory` [4.2] |
| 9 | `grace` | `--grace` [8.11] |
| 10 | `grace_time` | `--grace-time` [8.11] |
| 11 | `socket_buffer` | `--socket-buffer` [9.7] |
| 12 | `handles` | `--handles` [9.3] |
| 13 | `seed_is_os` | 1 for `--seed=os`, 0 for a given number [9.6] |
| 14 | `seed` | the number, 0 when `seed_is_os` is 1 [9.6] |

`--max-digits` and `--path` are **not** here: neither is observable to a running program.
One bounds what the compiler accepts and the other is where it looked for source.

A single section of `i64`s rather than a call per option: a limit is read once at task
setup, so an entry point each would be nine symbols to keep in step for no gain, and the
section is also what makes the values visible in the artifact's own bytes.

## 10. Starting the program

`almrt` owns `main`. It sets up the initial task, builds the shared values [4.2], and
then calls one fixed symbol that `almbe` emits:

```llvm
define i32 @alm_start(ptr %code)
```

It returns a status (§6) and writes the program's exit code through `%code`, which is
`i64` storage the caller owns.

One wrapper, rather than `almrt` calling `alm.<main>.start` directly, because [9.1] gives
`start` four forms and the mangled name carries the *module*, which is the program's
choice. The wrapper is where the forms become one signature:

- `start()` stores 0 and returns the call's status;
- `start(): int` passes `%code` as the result's destination.

**The 0-to-255 check is not the wrapper's.** [9.1] says a value outside that range makes
*the `return`* raise `Overflow`, so the check belongs where the `return` is — in the
lowered body, with that `return`'s site — and a wrapper that checked afterwards would
report the wrong expression and would also have to invent a frame to report it from.

The `inbox` forms are Phase 6: they give the initial task a queue [8.1], and there is
nothing to receive from until tasks exist.

## 11. Heap objects

Every heap object — a record, a `ref array`, a decimal — is laid out as a two-word
prefix followed by its payload, and a `ref` or a `tap` resolves to the **payload**:

```
          -16        -8          0
         [ length ] [ handle ] [ payload ... ]
                                ^ what a reference points at
```

- **`length`** is the element count of a `ref array` and 0 for a record. Immediately
  before the payload because [7.3]'s bounds check reads it on every index, which is the
  most frequent read in the layout after the payload itself.
- **`handle`** is the object's index in its task's object table. It is here, and not
  only in the table, so that *taking* a tap from a `ref` is one load: a `ref` is a bare
  payload pointer and has no other way to name its object.

**The payload comes back zeroed.** `alm_new` zeroes it, and nothing else initializes an
object: the compiler emits the allocation and then whatever the program assigns, so an
`int` field reads 0 and a `ref` field reads `nil` [7.6] only because the storage arrived
that way. This is not a courtesy. An assignment into an owning field releases what the
field held *before* storing (ir §3.4), so the very first `t.left := new(Tree)` after
`t := new(Tree)` hands `alm_release` whatever word was in `left` — and because reuse is
deliberate here, that word is a released object's. A stale non-zero word is then walked
as an object. The symptom is a fault deep inside a release, naming neither the
allocation nor the assignment; `almrt`'s `a_fresh_object_is_zeroed` is what holds this.

The task's **object table** holds what must outlive the object:

```
{ ptr payload, ptr type, i64 generation, i64 free }
```

**The generation is in the table, not in the object.** ADR-004 says "the generation lives
in the object header", and that cannot work: `StaleTap` has to be answerable *after* the
object is released, and a released object's storage is exactly what a later allocation
reuses. A table entry outlives every object that occupies its handle, so the comparison
stays meaningful. The ADR's claim about *cost* is unaffected, which is what it was
arguing: the generation is still not paid for per tap.

A `tap` is therefore one word, `(handle << 32) | generation`, and a dereference is a
table lookup and a compare — the one step [8.4] charges for reaching through a tap. A
`ref` is a bare pointer and reaching through it costs nothing, which is the difference
the step table already prices.

**Two words of prefix, while [8.4] prices a header as one unit.** The same separation as
everywhere else here: the unit table prices the program and is normative for
`OutOfMemory`; words describe the machine (§3.1). A layout that cost a program memory it
could observe would make `OutOfMemory` depend on this file, which is the one thing it
must not do. The object table is likewise runtime bookkeeping and outside live size,
bounded by `--tasks` and by each task's own `--memory`.

### 11.1 A decimal in the heap

A `fixed` place holds a **pointer**, not the digits (§3.1). [7.4] makes the intermediates
of `+`, `-` and `*` "exact however many digits they need", so a decimal is
variable-length and cannot live in a frame word; ADR-007 calls that the unbounded
intermediate and keeps it apart from a *stored* `fixed(p, s)`, which occupies the
`⌈p / 18⌉` limbs its declared precision fixes.

```
          -16        -8          0         8
         [ words  ] [ handle ] [ scale ] [ limb ] [ limb ] ...
                                ^ what the place points at
```

- **`scale`** is the low 32 bits of the first payload word and the **sign** is bit 32. A
  scale is at most 2³² - 1 (ir §2.2), so the two cannot collide.
- **The limbs** are base 10^18, least significant first, which is the radix [8.4] prices
  by: "one unit per 18 digits". `alm_core::decimal` computes in base 10^9 so that every
  limb product fits a `u64`, and repacks at this boundary — two 10^9 limbs make one 10^18
  limb exactly, so it is a repacking and not a base change (ADR-007).
- The prefix's `length` word holds the **payload words**, header included, because that
  is what `alm_release` gives back.

**A `copy` of a `fixed` allocates.** The place that holds a decimal owns its storage, so
two places sharing one object would release it twice. Decimals are immutable, so sharing
would be safe to *read*; it is the giving back that forbids it.

**A decimal's slot is an owning slot, and the IR does not say so.** `ir::Slot::owns` is
[7.6]'s question — does this place own a *reference* — and a `fixed` is a value, so the
answer there is no. §4's slot kinds answer a different question: what does this frame have
to give back on the way out. They are not the same question, and a decimal is where they
part.

## 12. Library procedures implemented in the runtime

Some of `std` [9] is written in Alúma (`lib/std/`) and some has to be in the runtime:
`writeLine` has to reach a file descriptor, `strInt` has to parse, `random` has to draw.

Those are **ordinary Alúma procedures that happen to be implemented in the host
language**. They are mangled as §5 mangles any procedure, `alm.std.<name>`, and they
follow the same convention: a status out, the result through `%out`, every argument a
pointer. Generated code cannot tell them apart from a procedure compiled from source,
which is the point — the alternative is a second calling convention for a list of names
that moves every time a piece of `std` is rewritten in Alúma.

§7's entry points are a different thing and keep their own names: those are the
*runtime's services* to compiled code — the task block, a charge, an allocation — and are
not procedures any Alúma program can name.

`alm_core::library::IN_RUNTIME` lists which names the runtime supplies, so that `almbe`
knows a call to one is a call it may emit rather than a dangling symbol, and so the list
cannot differ between the backend and the runtime.

A **deferred** call to one is declared the same way an ordinary call is. `run_defers`
mangles the callee itself, and it did so without declaring anything — invisible for as
long as nothing the runtime supplies could be deferred, and a link error the moment
`defer close(f)` [9.3] could be written.

### 12.1 The helpers only the compiler names

[9] makes sixteen library names "polymorphic built-ins checked by the compiler", and
several of [9.5]'s numeric ones need something the source text does not write:

- `min(a, b)` and `max(a, b)` on `fixed` give "the larger scale of its operands" [9.5],
  which the compiler computes and passes as a third argument.
- `floor`, `ceiling` and `truncate` differ in nothing but a rounding direction, so they
  are one procedure and a mode.
- `fromUnits(n, k)` carries its scale, and is also the `int`-to-`fixed` conversion that
  [7.4]'s "an `int` acts as a `fixed` of scale 0" needs, with `k` of 0.
- `strFixed(s, k)` is one of [7.4]'s rounding steps, so it takes the statement's
  `rounded` flag as well as the scale.
- `readLine(f, timeout)` and `readBytes(f, n, timeout)` [9.3] are the untimed reads "with
  a time limit in milliseconds", and the untimed forms cannot pass "no limit" as a number:
  "a negative limit raises `NegativeSize`", so every value outside the range of a real
  limit already means something else. These two carry the limit and the untimed forms call
  `readLine` and `readBytes`, rather than one symbol taking a sentinel it could not tell
  from a program's own argument.
- `ended(h)` [8.10] and `ended(v)` [8.12] are two procedures under one name. The word each
  takes is one word either way, and each reads it against a different table -- the task
  registry or the view table -- so a single symbol would have to guess which was written.
  Only the compiler knows, from the argument's type, so the view form is emitted under a
  name of its own.

Giving those a public name would make `std` answer to names [9] does not define, and
`almc` would then have to reproduce each one. So each is named with a `$` in it, which no
Alúma identifier can contain [2]: generated code calls them and a program cannot.

| Symbol | Arguments after `%out` | Result |
|---|---|---|
| `alm.std.int$abs` | `x` | `int`; `Overflow` on the smallest `int` [9.5] |
| `alm.std.int$min`, `alm.std.int$max` | `a`, `b` | `int`; total |
| `alm.std.int$sign` | `x` | `int`, -1/0/1; total |
| `alm.std.int$power` | `b`, `e` | `int`; `NegativeSize`, `Overflow` |
| `alm.std.fixed$abs` | `x` | `fixed`, same scale; exact |
| `alm.std.fixed$min`, `alm.std.fixed$max` | `a`, `b`, `k` | `fixed` of scale `k` |
| `alm.std.fixed$sign` | `x` | `int`, -1/0/1; total |
| `alm.std.fixed$units` | `x` | `int`; `Overflow` if it does not fit |
| `alm.std.fixed$whole` | `x`, `mode` | `int`; `floor`/`ceiling`/`truncate` by `mode` |
| `alm.std.fixed$fromUnits` | `n`, `k` | `fixed` of scale `k`; exact |
| `alm.std.fixed$str` | `x` | `String` [9.2] |
| `alm.std.fixed$parse` | `s`, `k`, `rounded` | `fixed` of scale `k`; `FormatError`, `NilReference`, `LostPrecision` |
| `alm.std.file$readLine` | `f`, `timeout` | `String` or `nil`; `Timeout`, `NegativeSize`, `IOError`, `BadEncoding` |
| `alm.std.file$readBytes` | `f`, `n`, `timeout` | `ref array of byte` or `nil`; the same |
| `alm.std.view$ended` | `v` | `bool`, true once the owner has ended [8.12] |

`mode` is the rounding-mode byte of `ir.md` §3.3, the same encoding the artifact carries.
`fixed$whole` is **not** a rounding step: [7.4] lists the rounding steps and these three
are not among them, so a discarded fraction is the point of the call and never
`LostPrecision`.

The list is `alm_core::library::EMITTED`, and `library::supplied` is the two lists
together — what `almbe` and the IR verifier ask. The checker and lowering ask
`in_runtime`, which is the public list alone, so only [9]'s own names resolve from
source.

`power` on a `fixed` base is **not** here. [9.5] requires a constant exponent and an exact
result, and [8.4] charges a `fixed` multiply by limb count, so the compiler unrolls it
into that many `dmul` instructions; a runtime loop would do the arithmetic uncharged and
`power(b, 1000)` would cost one step. On an `int` base the exponent need not be constant
and [8.4] prices `int` arithmetic as free, so there the loop belongs in the runtime.

### 12.2 Unwinding a frame

[8.4] charges "unwinding one procedure frame | 1". `almbe` emits it at the top of the
`unwind` block, not lowering: the failure edge is not in the block graph (`ir.md` §3.6),
so there is no instruction on it to carry a charge. Two compilers that both leave it to
the backend produce the same artifact, so the fixpoint is unaffected, and
`steps::Event::FrameUnwind` has said from the start that this row is the unwinder's.

Its status is **not** tested. "An operation cannot be interrupted" covers the unwind,
which is part of completing the raise; branching on it would park a task with an exception
half propagated, and under `--strict-steps` would raise `OutOfSteps` over the exception
already in flight. The balance still goes negative, so the task stops at its next charge —
in the handler, or in whatever runs after it.

### 12.3 Files [9.3]

A `File` is one word in a place, like any reference, and `nil` is zero. It is **not** a
pointer: it is `(index << 32) | generation` into the task's file table, the same split §11
gives a tap. [9.3] requires that "using a file after `close` raises `IOError`", and a
table slot has to be reusable — a loop of `open`/`close` would otherwise grow the table
without bound while the task's open files stayed at one. A bare index cannot have both:
the reused slot would make a stale `File` name whichever file arrived next, and the
program would read another file's bytes instead of hearing `IOError`. The generation is
what separates the two occupants, and it moves on at the `close`, not at the reuse.

The three standard streams are entries 0, 1 and 2 of that table, opened before the program
runs. They are not a special case beside it, because [9.3] makes them files: `stdout()`
answers "this task's handle" and `write(s)` "means `write(stdout(), s)`". Two mechanisms
would mean two buffers, and then whether `write(s)` reached the terminal before
`write(stdout(), s)` would depend on which one a program happened to use.

Three names take a `File` that the source may leave out — `write`, `writeLine` and
`readLine` — and the compiler supplies `stdout()` or `stdin()` for the short form. There is
one procedure, not two: [9.3] defines the short form *as* the long one. `writeErr` and
`writeErrLine` [9.2] name no file and keep their own one-argument shape, but their bytes go
into the entry `stderr()` names, for the reason above.

The open modes reach the runtime as an integer, `alm_core::abi::mode`: `ModeRead` is 0,
`ModeWrite` 1 and `ModeAppend` 2. They are not values a program can compute — [9.3] writes
them at the call site and `almc0` recognises them there, the way it recognises a rounding
mode [9.5] — so the numbering is private between the compiler and the runtime and belongs
here, where one copy of it can exist.

### 12.4 Tasks [8.1]

`sync` is a library procedure like any other in this section: `alm.std.sync` takes nothing
and answers nothing, and it is not an entry point of §7. That is not a small distinction —
`alm_yield` used to be one, and the reason it is gone is exactly this: a second way to park
would mean generated code had to know which name belonged to which act, and §12's whole
purpose is that it does not.

**`spawn` is the exception**, and the only call in this section whose parameters are not all
pointers:

```
alm.std.spawn(ptr %out, ptr thunk, i64 inbox, i64 argc, ptr args) -> i32
```

`%out` is the caller's place for the handle. `inbox` is 1 when the body's first parameter is
an `inbox of R`, which the runtime binds itself [8.1]. `args` points at `argc` entries of

```
{ i64 word, i64 kind, ptr ty }
```

one per parameter in declaration order. `word` is the argument's value and `kind` says what
the runtime does with it, which is [8.1]'s own division of the argument types:

| `kind` | Argument | What the runtime does |
|---|---|---|
| 0 | a scalar or a `reply` | passes the word through — "copied by identity" |
| 1 | a `mailbox of R` | passes it, and makes the new task a holder of the task it names [8.10] |
| 2 | a `ref R` | copies the graph through `ty`, "as a message is copied (8.2)" |
| 3 | a `File`, `Listener` or `publisher of R` | passes it, and clears the caller's place |
| 4 | a `view of R` | passes it, and records the new task as a holder of the view [8.12] |

`ty` is the descriptor (§13) for kind 2, the **caller's place** for kind 3, and null
otherwise. One field serving two purposes is deliberate: a moved argument has no descriptor,
and the move needs somewhere to write the `nil` that "the variable becomes `nil` when the
call succeeds" [8.1] calls for. The runtime does the clearing, not the caller — "when the
call succeeds" is a condition only the runtime can test, and a `spawn` that raised after the
caller had emptied its variable would have lost the file to nobody. It happens past every
refusal in the call and before the handle is written, which is what [8.1]'s "a `spawn` that
raises moves nothing" means in code.

Kinds 1 and 4 are both "a word, and one thing recorded", and both need a kind of their own
for the same reason: the runtime cannot tell a handle from an `int` by looking at it, and the
holder sets of [8.10] and [8.12] are built from exactly these arguments.

When `inbox` is 1 the first entry is **not read** — the runtime fills word 0 with
the task's own handle at step 4, which is the first moment that handle exists.

Because the flag and the count are immediates, this call cannot be declared the way §5
declares an Alúma procedure's. It is realized by an instruction (ir §3.9) and `almbe`
declares its callee by hand. An `i64` and a `ptr` travel in the same register under System
V, so a declaration that called them pointers would assemble, link, and pass the wrong
value.

A **task body** is "a procedure" [8.1], and procedures are second-class [7.2]. It is not
called directly: the runtime cannot assemble a call whose width it learns at run time, so
`almbe` writes one **thunk** per body,

```
alm.task.<mangled body name>(ptr %out, ptr words) -> i32
```

which loads a pointer to each word of the block and calls the body with them. That is what
`spawn` is given, and it is what `run_task` calls. §5 hands a callee a pointer to the
caller's *place* for each parameter, and the word block **is** that place: it is the
runtime's, it outlives the call, and a body that assigns to a parameter assigns into it.

One thunk per body, named from the body, so two `spawn`s of one body share it and the
output stays a function of the IR (ADR-008).

Every place is one word (§3) but not every one is *typed* as a word — a reference loads as
`ptr`, a `byte` as `i8` — so a narrow argument is zero-extended into its entry rather than
stored at its own width. The body reads eight bytes back at its own type, and on a
little-endian target a zero-extended word reads correctly as `i8`, `i32` or `i1`.

`send`, `answer`, `receive` and `await` take the descriptor of the message type as a
trailing argument, which is why their parameter counts in `library::IN_RUNTIME` are one
more than the source writes. `receive` and `await` also take the place they assign to, and
release what it held [7.6] before writing: see ir §3.9 for why that release is the
runtime's and not the caller's. `answer` is `send` through a `reply of R`, and `await` is
`receive` that waits — each is a second symbol rather than a flag, for the reason `spawn`
is not: a flag would be an immediate among the pointers.

A **reply** is one word too, `(index << 32) | 1`, naming a cell in a program-wide table.
Not a per-task one: "every copy refers to the same cell, which counts the answers it has
left" [8.2], and a copy can be in a task that neither made the reply nor will answer it. The
generation is always 1 because a cell is never reused — freeing one needs a reason to
believe no copy survives, which is [8.10]'s holder graph and not anything the table knows.

`self(queue)` and `link(h)` answer the word they are given. An `inbox of R`, a `mailbox of
R` and a `task of R` are all the same handle word; what differs is what a *program* may do
with each, which the checker decides and the ABI does not represent. What is left for the
runtime is the check: `self` asserts that the inbox is this task's, and `link` refuses the
`nil` word.

A **handle** is one word, `(slot << 32) | generation`, the split §11 gives a tap and §12.3
gives a `File`, and `nil` is zero. The generation counts from 1, so no live task's handle
is ever the `nil` word. It must survive the task it names: [8.10] makes `ended(h)` and
`failed(h)` answerable about a child that has ended, while [8.1] releases a task's heap "at
the end of the round in which it ends" — so the answer cannot be kept in the task's state,
and a bare slot index would have a reused slot answer for whatever used to be in it.

A handle therefore resolves to a **slot**, not to a number. A `send` in the round its
receiver was spawned in has no number to name — the boundary has not assigned one — and
[8.2] makes that send succeed, because the task "has not ended". Two consequences the
runtime cannot shortcut: a slot past the end of the registry is a reservation this round
rather than a bad handle, and "this slot holds no task" is not "this task has ended" — a
reserved slot is a task that does not exist *yet*. Reading the second as the first made
every `send` to a freshly spawned task raise `DeadTask`.

The slot is reserved when `spawn` is called and filled at step 4 of the next boundary,
where [8.1] assigns the number. **The slot is not the number.** Reservation order is
whichever thread reached the counter first; the number is "ordered by the creator's number
and then by creation order", computed at the boundary by sorting. Nothing may read one for
the other — step 1 of [8.3] writes output "in task-number order" and so sorts by number,
not by slot.

### 12.5 Views [8.12]

A **view** is one word, `(index << 32) | 1`, naming a cell in a program-wide table — the
same shape a reply has, and a program-wide table for the same reason: a `view` is read by
every task that was given it, and none of them shares a heap with the owner.

`publisher of R` and `view of R` are **the same word**. "They stand to each other as `inbox`
and `mailbox` do", so what differs is what a program may do with each, which the checker
decides and the ABI does not represent. The runtime's own check is the one the checker
cannot make: `publish` asserts that the publishing task is the cell's owner, because a
program can copy the word even where the type system says it may not hold it.

| Symbol | Arguments after `%out` | Result |
|---|---|---|
| `alm.std.newView` | `pub`, `v` | nothing; writes the same word to both places |
| `alm.std.publish` | `pub`, `root`, `ty` | nothing; `OutOfMemory`, `NilReference`, `BadContext` |
| `alm.std.latest` | `v` | `ref R` or `nil`; `OutOfMemory`, `NilReference` |
| `alm.std.version` | `v` | `Version`, a `fixed(36, 0)`; `NilReference` |
| `alm.std.awaitChange` | `v`, `seen` | `Version`; `Closed`, `DeadTask`, `Timeout`, `BadContext` |
| `alm.std.view$ended` | `v` | `bool` (§12.1) |

`publish` takes the published type's descriptor as a trailing argument, for the reason
`send` does: the snapshot is the same walk as a message copy.

A **version belongs to no task's heap.** It is a sealed copy, made by the message walk, with
every object carrying `READ_ONLY_HANDLE` (-2) in the handle word of its prefix (§11) — a
value no table entry can have, since handles index a `Vec`. That one word carries both of
the rules that follow from a version being shared and read-only:

- `alm_release` on such an object clears the place and frees nothing. A reader's reference
  into a version is an owner as far as generated code is concerned — `latest` answers "a
  read-only reference" and a program stores it in an ordinary variable — so releasing one
  has to be a no-op, or the first reader to overwrite its variable would take the version
  away from every other.
- a write through a reference into one raises `ReadOnly` [8.12]. `almbe` emits a load, a
  compare against -2 and a branch in front of **every write through a reference**; a write
  to a frame slot is not checked, because no slot can be inside a version. [8.4] charges
  nothing for the check, which is right rather than an omission: the table is the language's
  price list, and the check is this backend's way of answering a question the language asks
  rather than a step the program took.

Descriptor member kind 4 (§13) marks a `view` word inside a record, so that the copy walk
can *notice* one. Copying it is nothing — "`reply` and `view` values are copied by identity"
[8.2], so the verbatim copy is already right — but [8.12] clause (d) needs the receiving task
recorded as a holder, and a walk that could not tell the word from an `int` would never
record it. The words are collected during the walk and applied when the copy is adopted,
because the walk is the only place they are seen and adoption is the only place the
receiving task is known: a copy is detached in between and belongs to nobody.

**A version's storage is given back when the process exits.** "A version lives while any
task can reach it", and a reader keeps one alive by holding an ordinary reference into it,
which nothing counts — releasing a read-only object is a no-op, so the runtime is never
told when the last reader has dropped its reference. The *charging* of [8.12] is exact; only
the reclamation is late.

### 12.6 Time and randomness [9.6]

| Symbol | Arguments after `%out` | Result |
|---|---|---|
| `alm.std.now` | — | `int`, the round's clock reading in milliseconds |
| `alm.std.round` | — | `Round`, a `fixed(36, 0)`; 0 in a `share` initializer |
| `alm.std.sleep` | `ms` | nothing; `NegativeSize`, `BadContext`, plus whatever the park delivers |
| `alm.std.sleepRounds` | `n` | nothing; `NegativeSize`, `BadContext`, plus whatever the park delivers |
| `alm.std.random` | `n` | `int` with `0 <= r < n`; `NegativeSize` |

`sleep` and `sleepRounds` take `%out` and ignore it, as every result-less library procedure
in this section does (§5): the emitter passes `ptr null` and the runtime names the parameter
and does not read it.

**The clock is read once a round, by the boundary.** [9.6] makes `now()` "sampled once at
the start of each round, so every task sees the same value in a round", so the runtime reads
the operating system's clock at step 10 and once before round 1, and `alm.std.now` answers
what was stored. Nothing else in the runtime reads the clock for a program to see — the
grace budget of [8.11] is the one other wall-clock quantity, and it measures a wait rather
than answering one.

**Both sleeps park and loop.** A park is an interruption point, so a `Closed`, an owed
exception or a child's failure can leave either call instead of the sleep finishing; the
loop is re-entered only when the park delivered nothing. `sleep` holds a *deadline*, not a
remaining time, because the clock advances a round at a time: a task that asked to wake at a
reading wakes at the first round whose sample has reached it.

**A round waits for the clock in exactly one place.** Step 9, "expiries of timers", and only
when every live task is blocked, at least one of them in `sleep`, and none in `sleepRounds`
— [9.6]: "A round does not wait for time to pass unless every task is blocked and a sleeper
is the next thing due", and "A task in `sleepRounds` does not wait for time". The wait is
made with the boundary's lock held, which is where [8.3] puts a step that blocks on the
outside world: every task is parked, so nothing of the program runs while the process
sleeps.

**One stream per task, seeded lazily.** ADR-012 pins SplitMix64 and the seeding
`seed + task * 0x9E3779B97F4A7C15`. The state lives in the task's own `TaskState`, seeded on
the first draw rather than when the state is made: [8.1] numbers a task "at the boundary at
the end of the round in which tasks are created", and the number is what the stream is a
function of. `share` initializers draw from pseudo-task 0's stream, which is held apart from
the initial task's — they run on the initial task's thread, and a shared position would make
one program's draws depend on whether the other place drew first.

### 12.7 Signals [8.11]

No symbol of its own: a signal is not something a program calls. The runtime installs a
handler for `SIGINT` (2) and `SIGTERM` (15) in `main`, before the `share` initializers, and
that handler does two atomic stores and returns.

Everything else is step 7's. [8.11]: "An interrupt or terminate signal is an outside event
... applied at step 7 of the boundary at which it takes effect, as a `cancel` of the initial
task." So the step sets `cancelled` on slot 0 and nothing more; the closure marks the tree,
the waves make each task closing in turn, and `Closed` reaches every one of them at its next
interruption point. A signal has no path through the shutdown of its own.

**The status.** 128 + the signal number, which is "130 or 143", returned by `main` ahead of
whatever `start` returned. A `Closed` that leaves `start`'s body is a normal end, not a
failure (step 6), so it is neither reported nor status 1 — `main` applies the rule that
`finish_task` applies to every other task, and for the same reason it has to: the initial
task does not go through `finish_task`.

**A second signal** ends the process from the handler itself, with `_exit` and the *first*
signal's status, so that "without running any deferred call" is true of a clean-up that was
already running. `_exit` and not `exit`: the latter runs the C runtime's handlers.

**The backstop's one task that cannot be abandoned.** Stopping a task is a thread that never
runs again (§12.4), but slot 0's thread is the process's own, so for the initial task the
stop *is* the exit, with the signal's status and nothing else run. Only when a signal made it
closing: the other way is the ordinary one, "When the initial task finishes, it is marked",
and then its body has returned and its thread is waiting for children that have backstops of
their own.

**What a signal does not yet interrupt.** A task blocked in a read is blocked in the
operating system, not at the gate — §12.3's reads cross a boundary and then block in place —
so a signal arriving then is not applied until the read returns. [8.3] step 9 wants an
outside event to take effect at a boundary, and the reads that complete there are Phase 7's.
Until then, a second signal is the way out of a program waiting on input, which is the
behaviour a shell user expects anyway.

### 12.8 `ALM_JITTER`, and why it is not an option

Not part of the ABI a program sees: an environment variable the runtime reads in `main`,
whose only effect is to yield or sleep briefly at six points. It exists for the determinism
property test, `almbe::run::every_program_gives_the_same_answer_under_a_perturbed_
interleaving`.

[8.3] runs a round's tasks on real threads in an unspecified order and fixes every ordering
a program can see at the boundary instead. That is a property, and running a program twice
does not test one: a machine takes the same path through a race nearly every time. With
step 1's sort dropped -- so output order follows the `spawn` race rather than the task
numbers -- ten plain runs of `run-output-order` all gave the same wrong answer, and three
jitter seeds in ten gave a different one.

The six points are the ones where two tasks can race for an ordering something else fixes:
arriving at the gate (which thread runs the ten steps), `send` (step 5 sorts by sender
number then send order), `answer` (the first answer in a round wins), `publish` (step 6),
`spawn` (step 4 numbers by creator number then call order), and a task body's first
instruction. Each draws from a stream of its own, seeded from the variable and the thread --
never from the task's `random` stream [9.6], which it must not move.

**An environment variable and not a compiler option.** [8.4] makes the options "part of the
program's identity, so a replay must use the same ones". A knob that changed a program's
identity could not be used to show that one binary answers the same whatever the schedule,
which is the claim. One binary, several schedules, one answer.

## 13. Type descriptors

`almrt` allocates and releases objects it did not compile, so `almbe` emits a **type
descriptor** per type that reaches either:

```
{ i32 kind, i32 element_bytes, i32 units, i32 count, ptr members }
```

| Kind | Meaning |
|---|---|
| 0 | holds no references — releasing it is freeing the object and nothing else |
| 1 | a record — `members` is `count` × `{ i32 word, i32 slot_kind, ptr type }` |
| 2 | a `ref array` whose elements hold references — `members` is a **one-row** member table describing one element, and `count` is the element's words |

- **`element_bytes`** is the size of one element of a `ref array`, and 0 for a record.
  It is here because `alm_new` is given a *length* and has to turn it into bytes, and the
  length is the only thing the call site knows.
- **`units`** is what [8.4] prices the object at: for a record, the whole of it, which is
  a constant of the type. For an array it is the units of **one element**, because the
  length is not in the type — [8.4] prices a `ref array of T` at `1 + n × size(T)`, and an
  array of three-unit records is not an array of words. `byte` is the exception [8.4]
  states separately, `1 + ⌈n / 8⌉`, and `element_bytes == 1` is exactly that case [7.3].

A kind-2 element is described the way a record's field is, with §4's `slot_kind`, and for
the same reason: an element that *is* a reference is released and an element that
*contains* one is walked in place, which is the same distinction a field draws. One row
rather than a descriptor pointer alone, because a pointer alone cannot tell the two apart —
an element of type `ref Node` and an inline `Node` element would both carry `Node`'s
descriptor.

`slot_kind` is §4's, so a field holding a borrow or a tap is kind 2 there and is **never**
released, exactly as for a frame slot. One numbering for both because the mistake is the
same mistake: releasing a borrow frees an object its owner still holds.

**Units are not bytes, again.** A record of two `byte` fields is 2 units and 2 words; an
array of 16 `byte` elements is 2 units and 16 bytes. The unit table prices the program and
is normative for `OutOfMemory`; the rest of this file describes the machine (§3.1, §11).

### 13.1 The charge comes after the walk

ir §3.8 puts `chargedyn release p` immediately before the `release`, and [8.4] prices it
per object freed — a count that does not exist until the walk is done. So `chargedyn
release` emits nothing of its own, and the `release` emits the walk and then charges what
it returned.

[8.4] permits this: "an operation cannot be interrupted: if it costs more than the budget
left, it completes and the balance goes negative", so a charge after an operation that
could not have been stopped is the same charge. The verifier still requires the pair,
because the pair is what says the cost was accounted for at all.

### 13.2 Field offsets are words here, units in the IR

`ir::Field::offset` is in **units**, which is what [8.4] prices a record by. This file
lays fields out in **words**, and the two differ wherever a field is a fixed-length array
of `byte`. `almbe` therefore computes its own word offsets from the field types rather
than using the IR's, and the IR's offset stays what it is for: the size table.
