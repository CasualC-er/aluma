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

### 3.2 Data movement

| Instruction | Meaning |
|---|---|
| `copy d s` | value copy: `int`, `bool`, `char`, `byte`, `fixed`, record, fixed-length array |
| `move d s` | owner to owner: transfer, then set `s` to `nil` [7.6] |
| `taken d s` | take a tap: record `s`'s object and its generation [7.6] |
| `nil d` | set a reference or tap place to `nil` |
| `release p` | release the object `p` owns, depth first in field and index order; 1 step per object [8.4] |

`move` and `release` are separate because overwriting a non-`nil` owner does both, in
that order — release the old object, then move — and the step charges differ.

### 3.3 Arithmetic and comparison

| Instruction | Notes |
|---|---|
| `iadd`, `isub`, `imul`, `idiv`, `imod`, `ineg` | checked `int`/`byte`; `div`/`mod` Euclidean [7.3]; free [8.4] |
| `dadd`, `dsub`, `dmul`, `ddiv` | `fixed`; charged by limb count [8.4] |
| `dneg` | `fixed` negation; free |
| `rescale d s k mode?` | the one rounding instruction: `divide`, `rescale`, and the implicit rescale at an assignment [7.4] |
| `eq`, `lt`, `le` | `gt` and `ge` are `lt`/`le` with the operands swapped; `=` on one type only [7.1] |
| `same d a b` | `~`: reference or tap identity, true or false only [8.5.3] |
| `not d s` | `and` and `or` are control flow, not instructions: they short-circuit [7.1] |
| `bytecheck p` | the range check that makes `byte` assignment raise rather than wrap [7.3] |

There is **no** `imul`-with-wrap and no unchecked form of anything. `Overflow` and
`LostPrecision` are raised where [7.5] says.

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
| `ret p?` | leaves the frame, running deferred calls first [5.1] |

`exit`, `next`, `if` and `while` are all `br` and `brif`; the language has no `goto` and
no `case`, so every branch target is a block of the procedure being lowered.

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

### 3.7 Deferred calls

| Instruction | Meaning |
|---|---|
| `deferrec r f args` | build record `r`: a closed list of places and pre-evaluated temporaries, not a closure [1] |

One record per `defer` statement bounds the frame [5.1]. The records run in reverse order
on return, on fallthrough and on an exception, and a raising deferred call replaces the
outgoing exception.

### 3.8 Accounting

| Instruction | Meaning |
|---|---|
| `charge n` | a constant number of steps, one site per event (ADR-005) |
| `chargedyn k p` | a cost known only at run time: a copy price, or a limb count |
| `safepoint` | a yield point: the budget is tested here |

Never coalesced. Folding a block's charges into one subtraction moves the yield point,
which moves the round a following `send` lands in — so the charges are part of the
program's observable behaviour and not an implementation detail.

### 3.9 Tasks, links, replies and views *(Phase 6)*

Reserved: `spawn`, `send`, `receive`, `sync`, `await`, `awaitend`, `cancel`, `disown`,
`ended`, `failed`, `closing`, `link`, `replyto`, `answer`, `publish`, `newview`,
`latest`, `version`, `awaitchange`, `round`.

### 3.10 Input and output *(Phase 5)*

Reserved: the `File`, `Listener` and `Net` operations of [9.2], [9.3] and [9.7].

## 3. Instructions *(Phase 3)*

Three-address. Each instruction names its result place and its operand places. Includes
explicitly: place computations with their bounds and `nil` checks, charge sites
(ADR-005), safepoints, `try` region boundaries, `raise`, and `defer` record
construction.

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

See ADR-008. In short: first-occurrence ordering for the constant pool and string table,
module order = the `share`-init traversal of [4.2], no timestamps, no host paths, and no
map-iteration order anywhere in either compiler.

Two forms exist: a textual form for debugging, and the binary form that is the artifact.
Only the binary form is compared.

## 8. Verification

`alm-core` verifies every IR it loads (ADR-013.3): types, place legality, slot-map
coverage, charge-site presence, `try`-region nesting. Run on every compile in CI.
