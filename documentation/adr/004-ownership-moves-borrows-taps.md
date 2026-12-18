# ADR-004: Ownership with moves, borrows and taps, instead of a collector

Status: accepted. Supersedes the original ADR-004 (precise GC walking the frame list).
Plan reference: D4.

## Context

The first ADR-004 derived a precise collector over explicit frames from [8.5.1]'s
requirement that live size be recounted *exactly*. The derivation was sound; the premise
was not. Validating the memory model against the documents turned up four defects, and
all four are consequences of defining live size by **reachability**:

- Compiler-made temporaries are reachable from the call stack, and their number and
  lifetime are a codegen choice, so `OutOfMemory` depended on register allocation — the
  same cross-implementation hole the true-aliasing amendment [7.2] was added to close.
- Procedure entry was not an allocation point and a frame is not a heap object, so
  frame-resident data was uncounted; a recursive procedure with a large local array
  could exceed the limit by orders of magnitude without `OutOfMemory` firing.
- `fixed` intermediates were priced in steps but not in units, while a declared-but-empty
  `fixed` was charged its full ⌈p/18⌉. The pricing was backwards.
- The exact recount is O(heap) per allocation at the limit, and "collector timing is
  never observable" forbade amortising it by raising early.

A collector is also the one component of `almrt` that cannot be written in Alúma: it
must see frames, slot maps and addresses, all of which [8.5.3] forbids the language to
reveal. Keeping it meant the runtime was permanently foreign.

## Decision

Ownership, as specified in the rewritten [7.6]:

- A `ref` **owns** in a field, an array element or a local. `new` yields an owner.
- Assigning owner to owner **moves**, and empties the source. Assigning over a non-`nil`
  owner releases what it held first.
- A `ref` **parameter borrows**: it does not own, passing never moves, and a borrow may
  not be stored in a field or element nor returned.
- A **`tap`** is the non-owning reference. It may be stored, passed and returned, does not
  keep its object alive, and reaching through a released one raises `StaleTap`.
- Release is immediate, depth first in field and index order, and runs no user code.

## Reasons

- **Live size becomes arithmetic.** It is a running count — `+units` at `new`, `−units` at
  release, `+frame` at entry, `−frame` at exit — and every one of those points is named by
  the program text. All four defects above cease to exist rather than being patched, and
  [8.5.1]'s recount clause and the "collector timing is never observable" sentence are
  deleted rather than amended.
- **The machinery was already on the build list.** [8.4] already charges "unwinding one
  procedure frame", [5.1]'s `defer` already runs calls at scope exit, and ADR-006 already
  commits to status-and-branch unwinding. Release-on-scope-exit rides on all three.
- **The documents were already written this way.** Of 56 examples in the three documents,
  exactly one broke: `find` in [11], repaired by changing `ref` to `tap` in its signature
  and its local, with the body untouched. `push`, `drop`, `pop`, the hash-table resize,
  `concat` and `build` are move semantics line for line, unchanged. The collector was
  doing less work than the specification implied.
- **A stale target is an answer, not a crash.** For the simulation priorities
  (`justification.md` §1, items 2 and 4), "the entity I was pointing at is gone" is a
  modelling event. Reference counting would have kept the dead entity alive instead, and
  would still have needed a weak reference for this case — so it paid for a counter and
  delivered a silent resurrection. That asymmetry, not a preference for manual control,
  is why counting was rejected.
- **Message graphs become trees.** Owning references cannot alias or form cycles, and a
  `tap` cannot appear in a message type, so [8.2]'s copy no longer has to reproduce
  sharing or cycles: each object is copied exactly once.

## Taps cost nothing in the size table

A tap is a slot-and-generation pair. The generation lives in the object header — the
leading `1` that [8.4] already charges for a record and for a `ref array` — so taps add
nothing to the size of what they point at, and the table's worked examples ("a tree node
with a key and two children is 4 units", "a 1000-character string is 1001") stand
unchanged. Fixed-length arrays have no header and are therefore not separately
tap-able, which is consistent: they are inline in their container.

## Frames stay explicit; only the collector goes

ADR-003's frame objects remain, and so does the slot map, for two reasons that have
nothing to do with collection: frame storage is now **counted** in live size, and the
frame list is what gives [7.5]'s report its call chain and site index. The paragraph
below is carried over unchanged from the superseded ADR.

### The site table carries source text, not spans

A site table of "site index → source span" would resolve only against the original
source files, which are not present at run time and whose host paths ADR-008 forbids
recording. So lowering copies the **snippet text** of each site into a per-procedure
string table in the binary. `documentation/ir.md` §6 is normative for its layout.

## Consequences

- The IR needs move, release and tap-check operations, and lowering must emit releases
  at scope exit and on every unwind path. This is the main Phase 3 cost.
- Every tap dereference is a generation compare, charged one step. A tree walk pays one
  per hop. It is predictable, which is what lockstep wants, and it is the price of
  `StaleTap` instead of undefined behaviour.
- A graph, a back-pointer and a second index all need taps. That is real work for the
  programmer, and it is the cost this decision pays for everything above.
- `almrt` loses its largest component, which is what makes ADR-016 possible.
- Goal 2 of [1] loses the words "garbage collected". Its other two clauses, "no explicit
  freeing" and "no undefined behaviour", survive verbatim: nothing is freed by hand, and
  use-after-move is `NilReference` while use-after-release is `StaleTap`.
