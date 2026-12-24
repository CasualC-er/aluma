# The Alúma IR

**Normative** for `almc0`, `almc` and `almbe`. The canonical serialization of this IR
is the self-hosting boundary (plan §0): the fixpoint test of M7 and the
`almc0`-vs-`almc` differential (ADR-013) are byte comparisons on a file in this format,
so anything underspecified here is a source of spurious diffs.

Status: sections 1–8 are written. Instruction groups marked *(Phase 5)* and *(Phase 6)*
reserve their opcodes now and are defined when the runtime that gives them meaning is.

Bracketed section numbers point into `language_reference.md`.

## 1. Shape

Typed, three-address, over explicit frames (ADR-003). Not SSA: [7.2] makes aliasing
real and ordered, so a value cannot be assumed to live in a register across a call.

A **place** is a tagged reference to one of:

| Place | Meaning |
|---|---|
| frame slot | a local or parameter of a live frame |
| field | a record field of an object |
| element | an array element, after a bounds check |
| read-only | an object in the shared region [4.2] or in a version [8.12]; a write raises `ReadOnly` |

All parameters are places [7.2]. A non-variable argument materialises a caller
temporary and passes a place to it.

## 2. Types

Name-equivalent [7.1], so a type is an identifier into the type table, not a structure.
The table is written in first-occurrence order (ADR-008).

Two declared types with identical layout are **different entries**, because [3.5] makes
them different types and because both the size accounting of [8.4] and the reports of
[7.5] key on the entry. The entry therefore carries the declaring module and name when
it has one.

| Entry | Carries | Units [8.4] |
|---|---|---|
| `int` | — | 1 |
| `bool` | — | 1 |
| `char` | — | 1 |
| `byte` | — | 1 alone or as a field; ⌈n/8⌉ for an array of `n` |
| `fixed p s` | precision, scale | ⌈p/18⌉ |
| `record` | module, fields (name, type, offset) | 1 + Σ fields |
| `array n t` | length, element | n × size(t) |
| `ref t`, `tap t` | pointee | 1 |
| `refarray t`, `taparray t` | element | 1 + n × size(t) for the object |
| `inbox t`, `mailbox t`, `reply t`, `view t`, `publisher t` | message type | 1 |
| `task`, `File`, `Listener` | — | 1 |
| `named m n t` | module, name, underlying | size(t) |

`String` is `refarray char` [3.4] and has no entry of its own.

### 2.1 What the backend needs from an entry

Three things, and no more: its **unit count** for [8.4]; its **layout** — field offsets,
element stride, and the limb count of a `fixed`; and its **reference slots**, so a frame
or an object can be walked for release. A `named` entry forwards all three to its
underlying type: a tag changes what mixes with what [7.4], never a layout.

A unit is one 64-bit word [8.4]. The size table is normative, so a layout that cannot be
counted by it does not conform — which rules out padding a `byte` array to one byte per
word, and rules out aligning a `fixed`'s limbs at the decimal point (ADR-007).

### 2.2 The scale and precision limits are stated here, not inherited from a host

[7.4] sets no upper limit on a `fixed`'s precision, and the compiler option
`--max-digits` (default 1,000,000) is where a real one lives. **Its maximum is
normative**: 4,294,967,295, one less than 2³².

The reason is not that any implementation wants that number. A scale in `almc0` is held
in a Rust `u32`; a scale in `almc` is an Alúma `int`, which is a checked 64-bit signed
value [7.3], because the language has no unsigned 64-bit type. If each compiler capped at
what its host could hold, `fixed(p, 5000000000)` would compile under one and not the
other — a difference in accepted programs produced by nothing in the source, and
invisible to the `almc0`-vs-`almc` differential, which compares the IR of programs that
*do* compile. The ceiling is memory in any case: at that scale one number needs about
half a gibibyte of limbs.

## 2.3 The constant pool

Every operand is a place, so a literal has to reach one. The pool holds each distinct
literal once, in first-occurrence order (ADR-008), and two instructions read it.

| Entry | Carries |
|---|---|
| `int` | the value |
| `fixed` | sign, decimal digits, scale — as text, so no host width is implied |
| `bool` | the value |
| `char` | the code point [3.1] |
| `text` | the characters of a string literal |

A `fixed` constant's digits are stored as text rather than as limbs because the limb
radix is an implementation choice of `almc0`'s compile-time arithmetic (ADR-007) and must
not reach the artifact: the two compilers would then have to agree about a radix the
source does not mention.

## 3. Instructions

Three-address over places. **Every operand is a place** — there are no registers and no
value stack, so there is no load and no store: an instruction reads its operand places
and writes its result place. A temporary is an ordinary frame slot, which is what makes
[7.2]'s aliasing representable: a write through an alias is a write to the place both
names.

Instructions are grouped below by what they do. A group marked *(Phase 6)* is defined
when the runtime that gives it meaning is written; its opcodes are reserved now so that
the serialization does not renumber.

### 3.1 Places

A place computation is an instruction, not an addressing mode, because each carries
checks that are themselves observable [7.5].

| Instruction | Meaning | Raises |
|---|---|---|
| `slot n` | frame slot `n` of the current frame | — |
| `field p k` | field `k` of the object `p` refers to | `NilReference`, `StaleTap` |
| `elem p i` | element `i`, after a bounds check | `NilReference`, `StaleTap`, `IndexRange` |
| `shared m k` | the place of module `m`'s `k`-th `share` value [4.2] | `ReadOnly` on a write |

Read-only is **not** a marking instruction. Whether an object is shared-region or version
data is a flag in its header, so a write through a reference checks the header and raises
`ReadOnly` [4.2], [8.12]; only a `share` value's own place is statically known, which is
what `shared` names.

`field` and `elem` through a **`tap`** charge one step and check the generation [8.4],
[7.6]; through a `ref` they charge nothing, because a borrow or an owner cannot be stale.
The two cases are therefore distinct instructions in the serialized form, not one
instruction with a flag: the step cost has to be visible to the verifier's charge-site
check without consulting the operand's type.

### 3.2 Constants and data movement

| Instruction | Meaning |
|---|---|
| `load d k` | put constant `k` in place `d`: an `int`, `fixed`, `bool` or `char` |
| `newtext d k` | **allocate** a fresh `String` holding constant `k`'s characters |

These are two instructions and not one because they are two different events. [3.4] makes
a string literal "a new, mutable `String` each time it is evaluated", so `newtext`
allocates, adds units to the live size and is charged the copy price of what it creates
[8.4], [8.5.1] — and can therefore raise `OutOfMemory`. `load` does none of that and is
free.

| Instruction | Meaning |
|---|---|
| `copy d s` | value copy: `int`, `bool`, `char`, `byte`, `fixed`, record, fixed-length array |
| `move d s` | owner to owner: transfer, then set `s` to `nil` [7.6] |
| `taken d s` | take a tap: record `s`'s object and its generation [7.6] |
| `nil d` | set a reference or tap place to `nil` |
| `release p` | release the object `p` owns, depth first in field and index order, and leave `p` `nil`; 1 step per object [8.4] |

`move` and `release` are separate because overwriting a non-`nil` owner does both, and the
step charges differ. The order is A-013's: where the source is a computed place — the end of
a `field` or `elem` chain, so it can lie inside the object about to be released — a `move`
into an owning temporary comes *first*, then the `release`, then the `move` into the target.
Where the source is a frame slot no temporary is emitted, because no object owns a frame and
the release cannot reach it. Lowering that releases first and then moves out of a field
frees the chain it is walking.

**`release` empties the place, so it is idempotent.** Releasing `nil` is a no-op, and a
place that has been released holds `nil`, so releasing it again costs nothing and frees
nothing. This is not a convenience: a short-circuit `and` leaves one branch's temporary
unwritten, so the release at the end of the statement reaches a place the other path
filled on an earlier pass through the same block. Without the emptying that is a double
free, and finding it would need lowering to prove which paths wrote which temporary.

### 3.3 Arithmetic and comparison

| Instruction | Notes |
|---|---|
| `iadd`, `isub`, `imul`, `idiv`, `imod`, `ineg` | checked `int`/`byte`; `div`/`mod` Euclidean [7.3]; free [8.4] |
| `dadd`, `dsub`, `dmul` | exact `fixed`; charged by limb count [8.4] |
| `ddiv d a b k mode?` | `fixed` division at scale `k`: `/` and `divide` [7.4]; charged by limb count |
| `dneg` | `fixed` negation; free |
| `rescale d s k mode?` | `rescale`, and the implicit rescale at an assignment [7.4] |
| `eq`, `lt`, `le` | `gt` and `ge` are `lt`/`le` with the operands swapped; `=` on one type only [7.1] |
| `same d a b` | `~`: reference or tap identity, true or false only [8.5.3] |
| `not d s` | `and` and `or` are control flow, not instructions: they short-circuit [7.1] |
| `bytecheck p` | the range check that makes `byte` assignment raise rather than wrap [7.3] |

There is **no** `imul`-with-wrap and no unchecked form of anything. `Overflow` and
`LostPrecision` are raised where [7.5] says.

`ddiv` and `rescale` are the program's two **rounding** instructions, and they spell
their mode the same way: one byte, 0 for "no mode" and 1 to 6 for the six modes in the
order [7.4] lists them. No mode means the instruction is a *rounding step*, which raises
`LostPrecision` unless the statement said `rounded`; a mode is what the fourth argument
of `divide` and the third of `rescale` name, and "a call with a mode rounds as the mode
says, never raises `LostPrecision`, and is not affected by `rounded`" [7.4]. The `/`
operator never carries a mode. The exact operations — `dadd`, `dsub`, `dmul` — have no
mode field at all, because [7.4] makes all three exact and none of them can lose a digit.

### 3.4 Allocation

| Instruction | Raises |
|---|---|
| `new d t` | `OutOfMemory` |
| `newarray d t n` | `NegativeSize`, `OutOfMemory` |

Both charge the copy price of what they create [8.4] and add its units to the running
live-size count [8.5.1].

### 3.5 Control

| Instruction | Meaning |
|---|---|
| `br L` | unconditional |
| `brif p L1 L2` | on a `bool` place |
| `call d? f args` | a named procedure; 1 step to enter [8.4] |
| `callp d? p args` | through a procedure parameter [7.2]; same cost |
| `procof d M::f` | the code address of a named procedure, in a place of `proc` type [7.2]; free |
| `ret p?` | leaves the frame: result, then deferred calls, then the frame's owners |

**A procedure parameter is a type in the table, and `procof` is its only producer.**
[7.2] makes one second-class: "it cannot be assigned or stored", so an address is made at
the argument that gives it and consumed by the call that receives it, and reaches no field,
element or variable. The IR's `proc` type carries the parameter and result types for one
reason: `callp` names a *place*, and by then nothing else in the artifact says which
procedure put an address there, so the shape in the type is what lets the verifier check
the call at all. `procof` is free — [8.4] charges entering a procedure, and the `callp`
that consumes the address is where that charge sits, exactly as for a `call`.

`exit`, `next`, `if` and `while` are all `br` and `brif`; the language has no `goto` and
no `case`, so every branch target is a block of the procedure being lowered.

**`ret` releases the frame; lowering does not.** [5.1] fixes the order — "a `return e`
computes its result first. The deferred calls then run, and then control goes back to the
caller" — together with "objects the recorded call refers to stay reachable until it has
run". So the frame's owners are released *after* the deferred calls, and `ret` is the only
place that can know that. Lowering emitting a `release` per owning slot before each `ret`
would hand a deferred call a `nil` it was recorded with a live object for. §4's slot map is
what drives the walk, and the release charges of [8.4] are counted there.

An explicit `release` is therefore emitted only where the *program text* names the event:
an owner being overwritten [7.6]. That is the one release with an expression a report can
quote, which is the other reason to keep the two apart.

### 3.6 Exceptions (ADR-006)

| Instruction | Meaning |
|---|---|
| `tryenter r` | open region `r`, whose handler table the procedure carries |
| `tryleave r` | close it on the normal path |
| `raise e` | raise a named exception; captures the report record first (§6.3) |
| `reraise` | bare `raise` in a handler: keeps the original record [5.1], amendment A-003 |
| `status d` | read the pending-exception status, which is how a call returns a failure |

No `invoke`, no landing pads, no personality routine: [8.4] charges one step per unwound
frame, which a foreign unwinder cannot count, and [5.1]'s `defer` ordering becomes
ordinary control flow.

**The failure edge is not a branch in the block graph.** An instruction that fails
transfers to the **innermost open region's handler table**, and if no region is open it
leaves the frame with the exception still in flight. Lowering emits no branch for it;
`almbe` emits the status test after each instruction that can fail, and the open-region
stack — which §8.5 proves is the same on every path to a block — says where it goes.

Three reasons it is done this way rather than with an explicit edge per failure:

- **A handler is chosen by name, not by position.** [5.2] lets one `catch` list several
  exceptions and lets the last one name none, so the choice is a lookup in the region's
  handler table. An explicit edge would need an instruction that compares the in-flight
  exception against a name, and that instruction would exist only to re-encode a table
  the procedure already carries.
- **Nearly every instruction can fail.** A selector raises `NilReference`, `IndexRange`
  or `StaleTap`, arithmetic raises `Overflow` or `DivideByZero`, an allocation raises
  `OutOfMemory`. An edge each would split almost every block in two and make the block
  graph a poor description of the program's actual control flow.
- **It does not hide anything the verifier needs.** The regions and their handler labels
  are explicit, handler entry is an explicit label, and §8.5 checks the stack. What is
  implicit is only *which* instruction failed, and nothing in the IR depends on that: the
  report record is captured at the raise (§6.3), not reconstructed from the edge.

`status d` is therefore not emitted by lowering, and is reserved for `almrt`, which calls
into program code on the program's behalf — at a task body, at a deferred call and at a
`share` initializer — and must test the result rather than propagate it.

### 3.7 Deferred calls

| Instruction | Meaning |
|---|---|
| `deferrec r f args` | build record `r`: a closed list of places and pre-evaluated temporaries, not a closure [1] |

One record per `defer` statement bounds the frame [5.1]; `defer` cannot appear inside a
`while`, so the count is a property of the text. The operands are the call's arguments
already resolved under [5.1]'s two rules: a variable argument is the *place* it names, so
the call reads it when it runs, and anything else is a temporary slot written at the
`deferrec`. A record is therefore a closed list, and `almbe` needs no closure for it.

**Running the records is `ret`'s work, not lowering's.** They run in reverse order of
recording on every exit — return, fallthrough, and an exception leaving the frame — and
lowering emits nothing at the exit points to make that happen (§3.5). If a deferred call
raises, the remaining records still run, and the exception the frame leaves with is the
one from the *last* record that failed, in place of any exception already on its way out
[5.1]. That ordering is why `ret` releases the frame's owners only after the records have
run: "objects the recorded call refers to stay reachable until it has run".

### 3.8 Accounting

| Instruction | Meaning |
|---|---|
| `charge n e` | `n` steps for row `e` of [8.4]'s step table, one site per event (ADR-005) |
| `chargedyn e p [q]` | row `e`, priced at run time over the operands it names (below) |

**There is no safepoint instruction.** [8.4] puts the test at the charge, not at a point
of its own: "when the budget reaches zero the task is stopped as if it had called
`sync()`", and "an operation cannot be interrupted: if it costs more than the budget
left, it completes and the balance goes negative". So a charge *is* the yield point — the
subtraction and the test are one event — and an instruction that tested the budget
anywhere else would be a yield point the language does not have, which moves the round a
following `send` lands in. A loop always reaches one: [8.4] charges every condition, so
`while true do end;` is charged once per iteration. The IR had a `safepoint` until this
was worked through; it is gone, and nothing replaces it.

Never coalesced. Folding a block's charges into one subtraction moves the yield point,
which moves the round a following `send` lands in — so the charges are part of the
program's observable behaviour and not an implementation detail.

**A charge names the row it pays.** Determinism does not rest on the step *total*; it
rests on where the total crosses zero. A charge attributed to the wrong event has the
right total and the wrong yield point, and nothing about the numbers alone can tell the
two apart. Carrying the row makes the attribution part of the artifact, so the fixpoint
comparison checks that the two compilers agree about *why* each step is charged and not
merely how many. The thirteen charged rows are tagged in the order [8.4] lists them; the
fourteenth, "`int` and `byte` arithmetic, comparison, indexing | free", is the absence of
a charge.

A row is priced in one of three ways, and the verifier holds each to its own form:

- **Flat.** Every flat row of [8.4] costs exactly 1. Anything else means a cost was
  computed where it should have been looked up.
- **Run-time only.** A `fixed` limb count and a release walk: the count is a property of
  the value, not of the text ([7.4]'s intermediates have no declared precision, and an
  array's length and a `nil` field are not in the source). A constant here would be a
  guess, and the two compilers would have to guess alike.
- **Either way.** A copy price. `new(R)` creates one object whose size the type table
  fixes, a string literal a known length, and `new(array of T, n)` a known one wherever
  the text fixes `n`, so those sites charge a constant; an allocation whose length is
  computed, and `send` and `publish`, copy a shape the run decides. Folding is safe
  because the copy price of a statically known graph is a function of the IR, so both
  compilers fold exactly the same sites — and it is not coalescing, which is about
  merging two *events* into one charge.

  A lowering that leaves a statically known length unfolded is **not** conforming, even
  though the total is the same: a constant charge and a dynamic one are different bytes
  in the artifact, so the fixpoint comparison sees the difference.

**What a `chargedyn`'s operands are.** Fixed per row, and the row is in the instruction,
so a charge says what it costs without anything else having to be read:

| Row | first operand | second |
|---|---|---|
| releasing one object | the place whose graph is walked | — |
| `new`, where the length is computed | the length, an `int` | — |
| `fixed` add or subtract | the left operand | the right operand |
| `fixed` multiply or divide | the left operand | the right operand |

The two `fixed` rows name both, because [8.4] prices them over both: "the limb count of
the larger operand", "the product of the operands' limb counts". They named only the left
one until a reviewer pointed out that a cost calculator written from the instruction alone
would price every multiply by the left operand twice. The right one was recoverable from
the instruction on the next line — the verifier does require them adjacent — but a charge
that cannot be read on its own is a charge two compilers can disagree about.

The encoding carries the second operand for exactly those two rows and no presence byte
with it: the row fixes the arity and the row is already in the stream, so there is one
shape per program (§7).

**The operands must be the ones the instruction uses.** The verifier checks it. Nothing
did, so `chargedyn release s9` in front of `release s3` verified: the row was right and
the number of steps was computed from the wrong places, which is the same failure as
charging the wrong row.

**The one `chargedyn` whose operand is not a graph.** A copy price before `newarray` is
charged over an object that does not exist yet, so there is nothing for an operand to
reach. The operand is the **length**, an `int`, and the element type is the one the
`newarray` on the next line names; the object's size is `1 + n × T`, or `1 + ⌈n / 8⌉`
for bytes, per [8.4]. The alternative — emitting the arithmetic for the unit count and
charging over that — was rejected: `n × T` on a large `n` would raise `Overflow` from a
multiplication the program does not contain, where [8.5] wants `OutOfMemory`.

**Three rows no instruction carries.** A simple statement, a condition and entering a
procedure are placed by the shape of the program rather than by an instruction, so the
verifier cannot check them: it does not know how many statements there were. They are
audited against the parse tree instead, by `almc0/tests/charges.rs`, over every corpus
program that lowers. The fourth, unwinding a frame, has no emitted charge at all — the
unwinder counts it (ADR-006).

### 3.9 Tasks, links, replies and views *(Phase 6)*

Reserved: `awaitend`, `cancel`, `disown`, `ended`, `failed`, `closing`, `publish`,
`newview`, `latest`, `version`, `awaitchange`, `round`.

    p = spawn M::body [inbox] (a : tR, b) @site
    send t, m : tR @site
    answer r, m : tR @site
    d = receive q, m : tR @site
    d = await q, m : tR @site

`send` copies the graph at `m` into the queue `t` names [8.2]; `answer` does the same
through a `reply of R`, using up one of its answers; `receive` takes the oldest receivable
message into `m` and answers whether there was one, and `await` blocks until there is one.
All four carry `tR`, the type `ref R` the queue's or the reply's own type names — and that
is why they have instructions where `sync` is an ordinary call. A call passes places, and
`R` is in *neither* argument's type: the queue is a `task of R` and the message a `ref R`,
so only the pair together fixes it, and the backend needs it alone to emit the descriptor
of abi §13.

`send`/`answer` and `receive`/`await` are each one instruction with a flag, because [8.2]
defines each pair as one act with one difference — `answer` "sends the message `m` to the
task that made the reply, as `send` does", and `await` "does the same, but ... blocks". The
backend turns the flag into a different entry point, so nothing downstream branches on it.

None of them carries a charge. [8.4] prices a `send` and an `answer` at "the copy price of
the objects copied", and a `receive` pays for the release it may have to do first — all
three counts are the walk's, and the walk is the runtime's, exactly as for a release
(ADR-006). `receive` releases because `m` is an owning place [7.6] and only the result says
whether there is an assignment at all: releasing before the call frees the caller's previous
message on a receive that finds nothing, and releasing after it means branching on the
result.

`spawn` has an instruction for a third reason, and only because of its **arguments**. A
`spawn` with none was an ordinary library call until they arrived, and the body alone would
not have justified one. Two things do. Each copied argument needs its own descriptor, and a
call's argument list has room for places only. And the runtime cannot bind the parameters
itself: a body has as many as its declaration says, and nothing in Rust can assemble a call
of a width it learns at run time — so the backend synthesizes a thunk of one fixed shape per
body (abi §12.4), which is the other thing only the backend can write. `kinds` is carried
per argument: a plain word is passed through and a copied one names its message type, which
is [8.1]'s own division between "plain data ... copied as a message is copied" and "`reply`
and `view` values ... copied by identity".

The [8.4] charge is split the way the table splits it. `spawn` is priced at "1 plus the copy
price of the copied arguments": the 1 sits in front of the instruction, where the count is
known, and the copy price is charged by the runtime after the walk.

**`sync` has no opcode and will not get one.** It is a library procedure [9], so abi §12
already gives it the ordinary calling convention and a second instruction would have nothing
to do. The same holds for the thirteen one-step operations of [8.4]'s row — `round`,
`replyTo`, `link`, `cancel`, `awaitEnd`, `disown`, `ended`, `failed`, `closing`, `newView`,
`latest`, `version`, `awaitChange` — whose names stay in the reserved list above only until
their slices arrive, as calls rather than opcodes. Their charges are placed against the
`call` itself, which is the one place the verifier can check them: `charged_event`
recognises them from `steps::TASK_OPERATIONS` by name, since abi §12 leaves nothing else to
tell one apart from any other call. `self(queue)` is in neither list, because [8.4] gives it
no row at all — it renames a value the task already holds.

The rest of this list is reserved because each really does need an instruction — `publish`
snapshots a graph, `newview` and `latest` carry a version type — and a charge for one of
those rows is rejected until its instruction exists, so that a charge nobody can pay for
cannot reach an artifact.

### 3.10 Input and output *(Phase 5)*

Reserved: the `File`, `Listener` and `Net` operations of [9.2], [9.3] and [9.7].

## 4. Frames and slot maps

Every procedure declares a frame: the number of slots, and a **slot map** marking which
slots hold references. There is no collector to walk it (ADR-004). The slot map is read
for two other things: **releasing** a frame's owners on every exit path, in slot order,
and **counting** the frame's storage into the running live size of [8.5.1]. The frame
list itself supplies the `called from:` chain of a report (§6.3). The verifier checks
that the map covers every slot the body uses.

## 5. Charge sites

One per event in the step table of [8.4], never merged (ADR-005). A charge site carries
its constant cost, or a marker that the cost is computed at run time (copy price, limb
counts). The verifier checks that every chargeable event has one.

## 6. Site tables, source snippets and the report record

**Normative, and the reason is not debugging.** [7.5] requires the *runtime* to print
the source text of what was being evaluated:

```
uncaught Overflow in Stats::sum (task 1)
  evaluating: total + x
  called from: Stats::average
  called from: App::start
```

and `assert(c)` must show the text of `c` [9].

### 6.1 Why a span is not enough

A table of "site index → source span" cannot satisfy this. A span resolves only against
the original source file, which is not present when the compiled program runs, and whose
host path ADR-008 forbids recording in the artifact. So each procedure carries a **site
table**: site index → an offset into a per-procedure **string table holding the snippet
text itself**, which `almbe` emits as a data section and `almrt` reads when formatting a
report. A separate per-module table holds the **module-qualified procedure names**
(`Stats::sum`) and the declared exception names (`IntList::Empty`), which the report also
needs and which are likewise absent at run time.

The snippets are therefore part of the bytes the fixpoint test compares, which is
correct: they are a function of the source.

### 6.2 Snippet form

A snippet is the source text of the span, with comments removed, every run of
whitespace — newlines included — collapsed to one space, and the result trimmed. The
report format is line-oriented (`  evaluating: <text>`), so a snippet can never contain
a newline, and a statement spread over four lines prints as one line.

### 6.3 The report record is captured at the raise, not at the report

This is the part that is easy to get wrong. Exceptions unwind by explicit
status-and-branch (ADR-006), and unwinding **pops frames as it goes**, charging a step
per frame [8.4]. The report, however, is written much later: for the initial task when
the exception leaves it, and for any other task at the boundary at which the task ends
[8.6]. By then the frames the chain describes no longer exist. ADR-004's claim that the
frame list supplies the `called from:` chain is therefore only true *at the moment of the
raise*.

So, at the point an exception is raised — whether by an explicit `raise` or by a runtime
check — and **before any frame is popped**, the runtime captures a **report record**:

- the exception's identity (a predefined one, or a module-qualified declared one),
- the task number, or the initializer's `Module::name` when running in pseudo-task 0
  [4.2], which is the `(initialization of Module::Name)` form of [7.5],
- and, walking the still-live frame list innermost-first, one entry per frame: the
  procedure's qualified-name id and that frame's **current site index**.

The record travels with the in-flight exception. Capturing it costs one pass over the
frames, which the unwinder is about to make anyway.

**A bare re-`raise` keeps the original record.** [5.1] allows re-raising with a bare
`raise`, and [7.5] does not say which raise point the report then names. Naming the
original is the useful answer — it is where the fault occurred — and it is what keeping
the record gives for free. Logged as amendment A-003, because the reference should say
so explicitly.

**A deferred `OutOfMemory` needs no extra machinery.** When growth at a boundary pushes a
task over its limit, [8.5.1] says the exception is raised from "its next return from
`sync` or `await`" — so the raise point, and therefore the site in the record, is that
call, not the allocation or the `send` that caused the growth. Nothing has to remember
the earlier site.

## 7. Canonical serialization

Every integer is an unsigned LEB128 varint and every string is a varint length then
UTF-8, rather than fixed-width fields. A fixed width would make the artifact carry a
host's integer width — a scale is a `u32` in `almc0` and an Alúma `int` in `almc` — and
the two compilers would then have to agree about something the source does not mention
(§2.2). Opcodes are numbered by hand, in the order §3 lists them, with the ranges for the
Phase 5 and Phase 6 groups left empty, so that filling those in later does not renumber
everything before them and change every artifact's bytes without changing any source.

See ADR-008. In short: first-occurrence ordering for the constant pool and string table,
module order = the `share`-init traversal of [4.2], no timestamps, no host paths, and no
map-iteration order anywhere in either compiler.

Two forms exist: a textual form for debugging, and the binary form that is the artifact.
Only the binary form is compared.

## 8. Verification

`alm-core` verifies every IR it loads (ADR-013.3) and runs the verifier on every compile
in CI. With no interpreter to act as an oracle, the verifier is the thing that catches a
lowering bug as a *rejected artifact* rather than as a wrong answer much later.

It is also a **trust boundary**. `read` (§7) turns arbitrary bytes into a `Program`, and
a `Program` straight out of `read` has none of the invariants the constructors maintain:
a crafted file can name a type that does not exist, or make a record a field of itself.
Nothing may walk an unverified program — `units` recurses over the type graph and would
not terminate on a cyclic one. So `read` returns a program that is parsed, and nothing
more; `verify` is what makes it meaningful.

### 8.1 Types

- Every `TypeId` and `ConstId` is in range.
- **The value-edge graph is acyclic.** A type's *value* edges are a record's field
  types, an array's element type and a declared type's underlying type. A `ref`, `tap`,
  `inbox`, `mailbox`, `reply`, `view` or `publisher` is **not** a value edge: it costs
  one unit and the referent's layout is never consulted. This is the invariant that lets
  `units` and the release walk recurse, and it is not a verifier convenience — a record
  that contains itself by value is infinitely large, so [8.4] has no size to charge it.
  A record that holds a `ref` to itself is the ordinary case and must stay legal.
- A `ref` or `tap` names a record or a fixed-length array, never a scalar and never
  another reference — not a `ref array of T` either, which is itself a reference.
  The arm that let that one case through is the reason [3.2] now states the rule in
  full (A-012): this is the half the acyclicity argument rests on.
- `new` names a record.

**A record is identified by `module::name`, not by its fields.** This is what makes a
recursive record representable at all: interning `ref Node` needs `Node`'s id, and
interning `Node` needs the field's, so lowering **declares** every record of a module —
reserving its id with no fields — and then **defines** them. Nominal identity is also
what [3.5] asks for, since two declared types with one layout stay distinct.

### 8.2 Place legality

- A slot index is in range; a place register index is below the procedure's `places`.
- **A place register does not live across a block boundary.** Every read of one is
  preceded, *in the same block*, by the instruction that defines it. Place registers are
  the temporaries of one expression, and an expression does not span blocks — not even a
  short-circuit `and`, whose branches each recompute what they need. Requiring this of
  the lowering means `almbe` never needs a phi node for a place, and the verifier needs
  no dominance computation.
- A place register defined by `shared` is read-only [4.2]: it is never the target of a
  write. The check is static because, as §3 notes, a `share` value's own place is the
  one place whose read-only-ness the program text fixes.

### 8.3 Slot-map coverage

- `params` is at most the slot count; exactly the first `params` slots are marked as
  parameters.
- A slot's `owns` agrees with its type: true exactly when the type owns a reference, so
  the release walk of §4 cannot miss an owner or trip over a `tap`.
- **A parameter never owns**: it borrows, and the caller releases it [7.2].

### 8.4 Charge-site presence

- Every chargeable event carries a site index that is in range.
- A `charge` of zero steps is a lowering bug, not a free instruction: the events of
  [8.4] all cost at least one step, so a zero means a charge was computed rather than
  looked up.
- **Every instruction is classified as charged or free, exhaustively.** A charged one is
  immediately preceded by the charge naming its row, and — the converse, which matters as
  much — a charge for a row an instruction realizes is immediately followed by that
  instruction. A spurious charge moves the yield point exactly as a missing one does.
  Before the instruction, not after, because a task whose budget runs out must park at
  the charge rather than after doing the work. The classification is an exhaustive match
  in the verifier, so an instruction added later cannot skip the decision.
- A charge's number agrees with its row's pricing: flat rows cost 1, run-time rows may
  not be charged as constants, and a folded copy price is at least one step, since the
  table charges one per object and every site creates one.

### 8.5 Control flow and `try` regions

- Labels within a procedure are distinct, every branch target exists, and every block
  ends with exactly one terminator and contains no other.
- A region index is in range, and a region's handlers list the nameless handler last
  [5.2], at most once.
- **The open-region stack is the same on every path to a block.** The verifier walks
  the blocks from the entry, carrying the stack of regions `try.enter` has opened and
  `try.leave` has closed; reaching a block a second time with a different stack is an
  error. A handler's entry stack is the stack outside its own region, since the region
  is left before the handler runs.
- `reraise` appears only in a block reachable from a handler, because [5.1]'s bare
  `raise` is only meaningful where there is an in-flight exception.

### 8.6 Names and snippets

- Module names are distinct; a procedure's module field matches the module holding it;
  `(module, name)` pairs are distinct; `main` names a module in the program.
- A `call`'s target exists, and a `raise` names either a predefined exception or one the
  named module declares. The report prints these names from the module table at run time
  (§6.1), so a name with nothing behind it is a report that cannot be formatted.
- A snippet obeys §6.2: no newline, no run of two spaces, no leading or trailing space.
  The report format is line-oriented, so a snippet with a newline would corrupt the
  `called from:` chain rather than merely look wrong.
