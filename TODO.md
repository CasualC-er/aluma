# Alúma — build list: nothing → self-hosting native compiler

Plan and rationale: [documentation/implementation_plan.md](documentation/implementation_plan.md).
Section numbers in brackets point into [documentation/language_reference.md](documentation/language_reference.md).

Target: native code via textual LLVM IR, x86-64 Linux, no interpreter.
Artifacts: `almrt` (runtime, host), `almbe` (IR → LLVM → binary, host), `almc0` (stage-0
compiler, host), `almc` (the compiler, in Alúma), `std` + `support/` (Alúma).
The self-hosting boundary is the canonical IR file.

Legend: **M1–M9** are the milestones from the plan §5. `(par)` marks work that can run in
parallel with the phase above it.

---

## Phase 0 — Groundwork

- [x] Repo layout: `src/`, `lib/std/`, `lib/support/`, `tests/`, `documentation/adr/`
- [x] Cargo workspace: `alm-core`, `almc0`, `almbe`, `almrt`
- [x] CI: build, clippy, fmt, test; later the `-O0`/`-O2` differential and the bootstrap job
- [x] ADR-001 native via **textual** LLVM IR; `clang` + linker as subprocesses; x86-64 Linux only (D1)
- [x] ADR-002 host language and the four crates (D2)
- [x] ADR-003 IR shape: typed, three-address, places, explicit frames (D3)
- [x] ADR-004 ownership: owning `ref`, borrowed parameters, `tap`, release at named points (D4)
      — supersedes the original ADR-004 (precise GC), which reachability-based accounting invalidated
- [x] ADR-005 step charges are IR-level and not coalescable (D5)
- [x] ADR-006 exceptions by status-and-branch, no LLVM unwinding (D6)
- [x] ADR-007 decimal: base-10^18 limbs + scale (D7)
- [x] ADR-008 canonical IR serialization — the fixpoint artifact (D8)
- [x] ADR-009 tasks as OS threads with a round barrier (D9)
- [x] ADR-010 replay log format (D10) — blocks Phase 7
- [x] ADR-011 compiler collections live in `support/`, not `std` (D11)
- [x] ADR-012 RNG algorithm, pinned and documented (D12)
- [x] ADR-013 no interpreter: the four substitutes for an oracle (D13)
- [x] ADR-014 `--strict-steps` × `--steps` invariance as a CI property test (D14)
- [x] `documentation/ir.md` — skeleton, declared normative for both compilers and the backend
- [x] `documentation/amendments.md` — log for spec changes the implementation forces
- [x] **Conformance harness first** (D13.4): a test is a *directory* — main module + further modules + options + `args` + `[stdin]` + expected exit status, stdout, stderr or diagnostics; `run` / `compile-ok` / `compile-error` modes, with `#!error` line annotations for the errors [11] states inline
- [x] Extract every code example from the reference, guide and style guide into `tests/docs/` — 56 tests from 76 blocks, every block accounted for in `tests/docs/INVENTORY.md`
- [ ] Pin the stated outcome of the 27 extracted programs marked `run (UNPINNED)`: the documents give their output in prose rather than in a block, so each needs reading by hand. They compile and are expected to exit 0; their output is not asserted
- [x] Conformance matrix *started and maintained*: `tests/conformance/matrix.md`, a row per rule as each is implemented, with `todo` rows for the rest; no item above may be ticked without a row. **Completeness is the Phase 8 item, not this one**

## Phase 1 — Lexer and parser (`almc0`)

- [x] UTF-8 source reader; ASCII-only identifiers; byte-offset spans, with line and column derived on demand (columns counted in code points) — *no char-offset-from-start is kept, because nothing needs one*
- [x] Keyword table (the 52 reserved words, `also` through `while`, taken from the [2] list itself, not retyped) [2]; `std` not declarable
- [x] `#` comments to end of line, not inside literals
- [x] Integer literals, `0x` hex, the over-max rule and the under-`_` exception in **both** spellings, `9223372036854775808` and `0x8000000000000000` [2]
- [x] `fixed` literals `12v50`; scale = digits after `v`; decimal digits only — `0xFFv10` is an error, per amendment A-001 ([2] prose over the [10] grammar)
- [x] Char and string literals; escapes `\n \t \r \0 \\ \' \" \u{h}`; reject other escapes, raw line breaks, multi-code-point char literals
- [x] Glyph table incl. `:=` `:` `::` `~` `_` `/`, and the absence of a not-equal glyph [2]
- [x] Recursive-descent parser for all of [10], one token of lookahead
- [x] Parser: the over-max integer literal is legal **only** directly under `_` — use `IntValue::negated` there, and report `9223372036854775808` (or `0x8000000000000000`) as an error in every other position [2]; the lexer carries it as `IntValue::MinIntMagnitude` because the rule is about the parse tree, not the token
- [x] `generic` lines first; `import` lines next; instance imports among declarations [4.4]
- [x] Declarations: `const`, `enum`, `type`, `exception`, `share`, `proc`, with `also` / `private` prefixes
- [x] Types: predefined, `fixed(p,s)`, `array [n] of`, `record` with `private` fields, `ref`, `inbox`, `mailbox`, `reply`, `view`, `publisher`, `task [of]`
- [x] Statements: assignment (+ `rounded`), call, `void` call, `if/elsif/else`, `while`, `exit`, `next`, `defer`, `return`, `raise`, `try/catch`
- [x] Expression precedence levels 1–8, non-associative relations, `not` looser than comparisons [6]
- [x] Selectors on call results [6]
- [x] Diagnostics with spans, and recovery good enough to report several errors in one run; every recovery loop carries a progress guard, and `Diagnostics` is capped, so a recovery bug cannot grow without bound
- [x] Parser tests: every doc example parses clean, the AST dump is a function of the source alone (for the Phase 10 differential), and there is a negative test per shape of syntax error — a *source* round-trip waits for the Phase 12 formatter

## Phase 2 — Semantics (`almc0`)

Decided before starting (see `alm-core::diag`): a diagnostic is a primary line plus
indented notes with their own spans — [4.3] requires a containment cycle to be reported
"naming the cycle" — with no error codes, and a position names the **module**, never a
path, so that diagnostic text cannot depend on `--path` or on where the tree lives
(ADR-008). Negative tests are written alongside each rule, and `tests/conformance/matrix.md`
is what makes "alongside" checkable.

- [x] `almc0` driver: a binary taking source files and the [8.9] options, writing diagnostics to standard error; exit 0 clean, 1 rejected, 2 invoked wrongly
- [x] Harness runner: invokes the driver for `compile-ok` and `compile-error` tests; 45 of the 74 tests run for real, 29 wait on a backend

- [x] Module loader: file = module, `--path` order, implementation modules last, `Net` overridable [4.1]
- [x] Import graph: not transitive, no self-import, acyclic with the cycle named in the error
- [x] One flat namespace per module; imported module names occupy it [4.1]
- [x] `std` auto-import; shadowing by top-level, parameter and local declarations; the unhidable name list; `std::name` always reaches the library [4.1]
- [x] `private` on declarations and record fields; cross-module errors [4.1]
- [x] A private type may appear in the signature of a visible procedure: another module can pass its values around but cannot name the type [4.1] — the privacy check on a qualified name gives the second half, and nothing rejects the first; both now pinned by tests
- [x] Declaration-before-use; `also` groups and their rules [4.3]
- [x] By-value containment cycles and alias loops in type groups, errors naming the cycle [4.3]
- [x] Name-equivalence type identity; every `record` its own type [3.5, 7.1] — *`ref` nullability is in the zero values; that `nil` may be assigned to any `ref` is checked when the assignment rules land*
- [x] Zero values for every type [3.3]
- [x] Constant expression evaluator: `const`, `enum`, sizes, `fixed(p,s)` arguments, unbounded decimal — *calls do not fold; see QUESTIONS.md 4*
- [x] `fixed` scale rules: `+ -` max scale, `*` sum, `/` sum, `int` as scale 0, `int/int` rejected [7.4] — *an intermediate carries a scale and no precision, because [7.4] makes intermediates exact and checks precision only at an assignment*
- [x] Assignment checks: `Overflow`, `LostPrecision`, `rounded` [7.4] — *the two exceptions are raised at run time, so what Phase 2 checks is what may be assigned to what (amendment A-005, generalising the tag rule to every named type), that only a variable is assigned to, and that `rounded` is written on an assignment of a number*
- [x] The rounding-step set and the single-rounding special case (syntactic) [7.4] — *`almc0::rounding`, which Phase 3 lowering calls to decide where to round; a multi-step `rounded` assignment is a warning, see QUESTIONS.md 7*
- [x] `divide`/`rescale` with and without a mode; the six rounding modes [7.4]
- [x] Named number types and tags: `+ -` and comparison rules, everything else untagged, assignment and argument rules [7.4] — *`_` keeps the tag, amendment A-006; the argument rules wait on calls, item below*
- [x] `=` only on reference-free values; `~` only on refs/mailboxes/views [7.1]
- [x] Parameter rules: all by reference, variable arguments match exactly, non-variable arguments become temporaries [7.2] — *`almc0::sig` is the signature table, built before any body, because a call may precede its declaration*
- [x] Procedure parameters: `proc(T,...):T` types, exact match, second-class [7.2] — *they live outside `locals`, having no type a variable could have; passing one on is allowed [7.2]*
- [x] Statement checks: `void` required and forbidden cases, `exit`/`next` inside `while` only, `defer` not inside `while`, nameless handler last [5] — *`void` is decided from the signature, so it is silent for library procedures until their signatures land*
- [x] Message-type reachability: no `inbox`/`mailbox`/`publisher`/`task`/`File`/`Listener`/`tap` [8.2] — *`almc0::restrict`, one walk for all three rules, checked where the type is written*
- [x] `spawn` argument rules: exact types for `mailbox`/`File`/`Listener`/`publisher`, no `inbox`/`task`, the movable ones must be variables, plain data must be a message type [8.1]
- [x] `share` type restrictions [4.2]
- [x] Published-type restrictions [8.12]
- [x] `start` in the main module only, in one of the four forms [9.1] — *the module rule is the loader's; the four forms are checked here*
- [ ] Builtin signature checking for the polymorphic set [9] — *done: the numeric set [7.4], plus `len`, `fixedStr` and `spawn`. Left: the task, handle and view calls (`send`, `receive`, `await`, `sync`, `self`, `replyTo`, `answer`, `cancel`, `awaitEnd`, `disown`, `ended`, `failed`, `closing`, `newView`, `publish`, `latest`, `version`, `awaitChange`, `round`, `link`), which are ~20 arity-and-type checks best written beside the runtime that gives them meaning (Phase 6)*
- [x] Generic modules: `generic type/const/proc` lines, argument fitting, procedure-argument exact match, builtins rejected as arguments [4.4] — *`almc0::generic`; the declared signature resolves in the generic module's scope, not the importer's, which is what made a wrong procedure fit*
- [x] Generic instances in name resolution (review.md, resolve.rs:663) — *all three closed, and (a) was already fixed; an argument resolves as the kind its parameter asks for, because the parser cannot tell a type name from a constant name*
- [x] Instance interning: one instance per (generic, arguments) program-wide; argument equality by type identity / constant value / procedure declaration [4.4] — *the table is `almc0::instance::Instances`, built during `types::build` because an instance's types have to exist before any declaration that names one resolves. Argument identity is `Eq` on `Argument`, which is [4.4]'s rule spelled as a comparison rather than as a rendering of it, so `1.0` and `1.00` given to the same module are one instance*
- [x] Opaque `T`: reject `=`, ordering, arithmetic, `nil` comparison, indexing, field selection, transitively through records and arrays; check once per module [4.4] — *already fell out of the type predicates; now pinned by a test that exercises all seven*
- [x] Nested instantiation depth limit 32, error naming the chain [4.4]
- [ ] Message/share type checks for instantiated types reported at the import [4.4] — *the walk and the instance table are both in place; what is missing is applying the walk to the substituted type at the import*
- [ ] A negative test per compile error above

## Phase 3 — IR and lowering (`almc0`, `alm-core`)

- [x] IR types; `documentation/ir.md` filled in — *§2 (types) and §3 (instructions) are normative; the Phase 5 and Phase 6 groups reserve their opcodes*
- [x] Textual IR form (for debugging) and binary form (the artifact) — *LEB128 varints, hand-numbered opcodes, a constant pool; `read` is total and never panics on a damaged file*
- [x] Canonical serialization (D8): first-occurrence ordering, no timestamps, no host paths — *`almc0 -o <file>` writes the artifact, and `tests/artifact.rs` compiles the whole corpus twice and again from a copy of the sources under a different path, comparing bytes. Until that landed the property was pinned only on hand-built fixtures, which cannot show that the **bytes are a function of the source** — the one thing the fixpoint comparison of M8 rests on*
- [x] `--max-digits`' **maximum** stated normatively in `documentation/ir.md`, not left to the host type — a scale in `almc` is an Alúma `int` [7.3] and in `almc0` a `u32`, so two compilers capping by their host's width would accept different programs from the same source (QUESTIONS §6)
- [x] IR verifier in `alm-core`: types, place legality, slot-map coverage, charge-site presence, `try`-region nesting (D13.3) — *`documentation/ir.md` §8 is now normative in six parts; the verifier is also the trust boundary for `binary::read`*
- [x] Records are **nominal**, identified by `module::name`, with a declare-then-define path — *found by the verifier before any test ran: a `Node` holding a `ref Node` was unrepresentable under structural interning (`documentation/ir.md` §8.1)*
- [x] The type graph is acyclic **once reference edges are removed** — *the real invariant behind `units` and the release walk; a record holding itself by value has no finite size, while one holding a `ref` to itself is the ordinary case*
- [x] Place model: frame slot / field / element / read-only object (D3) — *every operand is a place, because [7.2]'s true aliasing is only representable if a parameter **is** the caller's storage*
- [x] Argument passing: places for variables, caller temporaries for non-variables, true aliasing in program order [7.2] — *and a third case A-010 added: a `tap R` given to a `ref R` parameter is converted into a borrowing temporary at the call, which is why `Slot` needs a `borrows` state distinct from both `parameter` and `owns`*
- [x] Explicit frame objects with compile-time slot maps — now for live-size accounting and the report's call chain, not for a collector (D4)
- [x] Release points: overwrite is emitted; **frame exit is not** — `ret` releases the frame from the slot map, on every exit alike (`documentation/ir.md` §3.5) — *the first shape was wrong and the unwind question is what found it: lowering released the frame's owners before `ret`, and [5.1] runs the deferred calls first and keeps "objects the recorded call refers to" reachable until they have. One instruction cannot be emitted per exit path when one of the exit paths is an exception nobody branched to*
- [x] Tap representation: slot and generation in the object header, and the generation compare at each dereference (D4) — *the compare is not an instruction: `field` and `elem` carry it, and `through` is what says whether it happens. The step [8.4] charges for it **is** emitted, and the verifier requires it immediately before, because whether a dereference went through a tap is a fact about an operand's type that no later pass can recover — and one step early or late moves the round a following `send` lands in*
- [x] Site tables: per-procedure site index → **snippet text** in a per-procedure string table, not a span — [7.5] needs the source text at run time, when the source file is absent and its path is forbidden by D8 (D4, `documentation/ir.md` §6)
- [x] Strict left-to-right evaluation, incl. target index expressions before the right-hand side [6]
- [x] Short-circuit `and`/`or` — *lowered as control flow, not as instructions*
- [x] Value-copy vs move-vs-tap assignment [3.5, 7.6]
- [x] `tap` and `byte` in the lexer, grammar, AST and type graph [3.1, 3.2, 7.3, 7.6]
- [x] Taking a tap: `ref R` to `tap R` is accepted, the reverse is rejected [7.6]
- [x] A tap reaches fields, elements and `~` exactly as a borrow does [7.1, 7.6]
- [x] Moves: assigning owner to owner empties the source; overwriting a non-`nil` owner releases first [7.6]
- [x] The two borrow clauses: a `ref` parameter may not be stored in a field or element, nor returned [7.2, 7.6] — *one rule, not three: a borrow may not reach an **owning place**, and a `tap` target is always allowed (A-009). An owning local is in none of [7.2]'s three lists by name, yet it is the escape the first clause exists to stop*
- [x] `byte` range check on assignment, and no wrapping [7.3] — *a byte-valued expression is computed in `int` temporaries and narrowed once, at the write, where `bytecheck` guards it; computing in a byte-width temporary would wrap before anything could object. The verifier rejects a narrowing copy that is not guarded, which is the only way the omission would ever be noticed: without it the IR verifies and `b := 300` silently becomes 44*
- [x] A `tap` is rejected in a message type, a published type and a shared value [8.2, 8.12, 4.2] — *`almc0::restrict` already walked all three with `tap` in every list; this adds the tests that pin it*
- [x] `new(R)` and `new(array of T, n)` lowered; `NegativeSize` is the backend's — *and the checker typed `new` as `Unknown` until lowering asked, so `n := new(Cell)` with `n` an `int` had compiled in silence*
- [x] Bounds checks (`IndexRange`) and `nil` checks (`NilReference`) — *not instructions either: §3.1 makes them part of `field` and `elem`, which is why a place computation is an instruction and not an addressing mode. What lowering owes them is the **site**, so [7.5] can print the expression that failed, and it emits one per selector*
- [x] Selector chains on call results, reading from temporaries [6] — *one walk serves a designator and a call's result, because [6] draws no distinction: `referent` reads through a reference result and leaves a record or array one alone. "It cannot be the target of `:=`" needs no check — a target is lowered by `place_of`, which only accepts a designator*
- [x] `try` regions; multi-name handlers; nameless handler; `raise` and bare re-`raise` — *the failure edge is **not** a branch in the block graph (`documentation/ir.md` §3.6): a handler is chosen by name from the innermost open region, nearly every instruction can fail, and drawing the edges would double the graph without telling the verifier anything it cannot read from the region table*
- [x] `defer` records: bound places + pre-evaluated temporaries; reverse order; run on return, fallthrough and exception; the exception the frame leaves with is the one from the **last** record that failed [5.1] — *`deferrec` is lowering's whole contribution; running the records is `ret`'s, like frame release*
- [x] Charge sites per the step table, one per event, not coalesced (D5, [8.4]) — *statements, conditions, procedure entry, `fixed` arithmetic, allocation and release are charged; the task and I/O events wait on their phases*
- [x] An owning temporary is released at the end of its statement, and a condition's where the condition is consumed (A-011) — *[7.6] lists four release points and a temporary is none of them. Left to frame exit, a task's live size would depend on how many call sites a procedure happens to contain, and [8.5.1] makes live size observable through `OutOfMemory`. Forced one change to the IR: `release` empties its place, so that the release at the end of a statement is idempotent on a path a short-circuit `and` left unwritten*
- [x] Safepoints — *there are none. [8.4] puts the budget test at the charge ("stopped as if it had called `sync()`", and "an operation cannot be interrupted"), so a charge is the yield point; a separate `safepoint` would be a yield point the language does not have. The instruction is removed from the IR and `ir.md` §3.8 records why*
- [x] Size-unit computation per the size table, as compile-time constants where possible [8.4] — *`new(R)`, a string literal and `new(array of T, n)` with a constant `n` all fold; a computed length charges `chargedyn copy` over the **length**, the one dynamic charge whose operand is not a graph (`ir.md` §3.8), because emitting `n × T` would raise `Overflow` from a multiplication the program does not contain where [8.5] wants `OutOfMemory`*
- [x] Lowering golden tests: textual IR snapshots for the doc corpus — *`tests/golden.rs` over `tests/golden/*.ir`, 19 of them. Re-approve with `ALM_BLESS=1 cargo test -p almc0 --test golden` **and read the diff**. A case that stops lowering while it has a snapshot, and a snapshot with no case, are both errors: the first is the regression this exists to catch, the second is dead weight that would still pass*

## Phase 3b — `almbe`: IR → LLVM → binary

- [x] `almrt` ABI definition in `alm-core`: frame objects, places, exception status, step counter, allocation and charge entry points — *`documentation/abi.md` is normative, `alm-core::abi` is the machine-readable half, and the tests read the document so the two cannot drift. Word count is kept distinct from [8.4]'s unit: the unit prices the program and is observable through `OutOfMemory`, the word describes the machine, and they differ for `byte`*
- [x] Textual `.ll` emission for the whole IR (D1) — *46 of the 72 corpus programs emit and assemble; the other 26 are 22 the front end does not lower yet and 4 that need `shared`, which is Phase 6. `llvm-as` is the grammar, and a program `almbe` cannot emit is named by `NotYet` rather than mis-emitted. The last gap closed was abi §13 kind 2, a `ref array` whose elements own references: the descriptor carries a one-row element table and the units of **one** element, since `1 + n × size(T)` [8.4] prices an array of three-unit records as records and the runtime had been pricing it as words*
- [x] Exceptions as status-and-branch; no `invoke`, no landing pads, no personality (D6) — *`abi.md` §6.1 fixes the program-wide exception numbering and §6.2 the dispatch: a `try` region is not a run-time object, `tryenter` and `tryleave` emit nothing, and one dispatch block per region is shared by every failure site inside it. The open-region stack is one computation (`ir::regions`), read by the verifier to check §8.5 and by the backend to decide where a failure goes — two would come apart as a failure in the wrong handler. A bare `raise` is a branch and nothing else, which is what keeps A-003's original report record*
- [x] Frame linking and slot-map emission as data sections (D4) — *abi §3: one `alloca` for the whole frame, not one per slot, because the release walk and the report chain must find the slots of a frame they did not compile, from a pointer alone. The slot map and the site table are `private unnamed_addr constant` globals named after the mangled procedure*
- [x] Function and call attributes: nothing `readnone`/`willreturn` that can raise, release or yield; frame stores ordered before calls that can release; step counter not hoisted (§2.4) — *abi §8. Held two ways: a static scan over every emitted program for the forbidden attributes, and the `-O0`/`-O2` differential below, which is the only check that can tell a wrong attribute from a harmless one. Adding `willreturn memory(none)` to the runtime declarations makes 18 of 23 programs disagree between the two levels*
- [x] `almc0` option parsing for all of [8.9], recorded in the IR; `almbe` bakes the values into the binary as a data section, which is where `almrt` reads its limits from — the options are part of the program's identity [8.4, 8.9] and the generated program takes no switch of its own (`alm-core::options`) — *abi §9: `@alm_options`, one `i64` per field, in a documented order the tests read out of the document*
- [x] `clang` and linker invocation; link against the `almrt` archive — *`almbe` is a binary now: artifact → verify → `.ll` → `clang`. The archive's path is `--runtime` with no default, because guessing one turns a missing archive into "undefined reference to alm_task" instead of a sentence*
- [x] `-O0` and `-O2` pipelines — *`almbe -O0|-O2`, passed through to `clang`; `ALM_CC` names the compiler so CI can pin a version*
- [x] **`-O0` vs `-O2` differential harness in CI from the first running program** (D13.2); corpus restricted to programs with no outside events, or run under a pinned replay log and an explicit `--seed` — [8.7.2] guarantees determinism only given the same outside events in the same rounds (ADR-013) — *23 programs compared, 0 differ. The run gate itself grew three holes' worth of fixes along the way: it linked a stale `libalmrt.a` (the rlib, not the archive, so runtime changes were invisible between builds), it hung rather than failing on a program that never terminates, and it was not in CI while six other gates were*
- [x] LLVM version pinned in CI; emission kept to a conservative subset; tested against two versions — *the `llvm` job runs the emit and run gates against LLVM 21 and 22, with `ALM_CC` and `ALM_LLVM_AS` naming the versioned tools; `ALM_LLVM_AS` asserts the named assembler runs rather than falling back, since a silent fallback made the matrix test one version twice*

## Phase 4 — `almrt` core, sequential → **M1**, **M2**

- [ ] Replace trial-subtraction long division with Knuth algorithm D in `alm-core::decimal`, checked against the present implementation by the differential suite — the cost is `digits(a) × limbs(b)`, which [8.4] prices at run time but nothing prices during constant folding (measured: 60,000 ÷ 30,000 digits is 1.55 s)

- [x] Object layout and per-task heap — *abi §11: a two-word prefix `{ length, handle }` before the payload, and a per-task object table `{ payload, type, generation, free }`. The generation is in the **table**, not the object: `StaleTap` has to be answerable after the object is released, and the object's storage is exactly what the next allocation reuses — ADR-004's "the generation lives in the object header" cannot work*
- [x] Records: inline in a local, a field or an element, reached by word offset; type descriptors with a member table, and the release walk over them — *a record is the ordinary shape of a list, so its descriptor is self-referential: `descriptor_of` reserves the global's name before recursing, and a member table is named after the descriptor that owns it rather than by a counter, which is what two tables with one name cost the first time a `Node` held a `ref Node`*
- [x] The allocator, and release as a runtime entry point called from compiled code (D4) — *`alm_new` answers null having raised `OutOfMemory`, since its result is the object and it has no status to return; `alm_release` returns the objects freed, which is what makes the `chargedyn` before it concrete (abi §13)*
- [x] Live-size as a running count: `+units` at `new`, `-units` at release, `+frame` at entry, `-frame` at exit [8.5.1] — *all four, pinned by `tests/conformance/run-out-of-memory` and `almrt::tests`. A frame refused for want of memory is not on the frame list, so its report has no chain — which is the `None` arm of the report writer doing what abi §3 says*
- [x] Generation counters and `StaleTap` [7.6] — *a tap is one word, `(handle << 32) | generation` (abi §11), not a pointer: `alm_tap` reads the handle out of the object's prefix and `alm_deref` compares against the table. Handles are **reused** from a free list, which is what makes the generation load-bearing — without reuse no handle ever has two occupants and the null payload answers every question, so the first version of the test passed with the generation compare deleted*
- [x] `int`: checked arithmetic, `Overflow`, Euclidean `div`/`mod`, `DivideByZero`, the min-int/`_1` case [7.3] — *`tests/conformance/run-int-arithmetic` runs [7.3]'s own worked examples and catches all five failures. Writing it found a backend bug: a `try` whose body always raises leaves no ordinary edge out of the body, so the region walk — seeded only from the entry block — never saw the regions after it, and the backend emitted branches to dispatch labels it had not emitted. The walk is a fixpoint now, because a handler's own stack is the thing being computed*
- [x] Decimal: base-10^18 limbs, exact `+ - *`, division at the sum of scales, comparison by value, `Overflow`/`LostPrecision` at assignment [7.4] — *a `fixed` place holds a pointer, not the digits: [7.4] makes the intermediates "exact however many digits they need", so a decimal is variable-length and cannot live in a frame word (abi §11.1, ADR-007). `alm_core::decimal` keeps base 10^9 internally, which is not observable because every cost flows through `steps::fixed_limbs(precision)` with 18 digits a limb — declared precision, never `limbs.len()`*
- [x] `divide`, `rescale`, all six rounding modes; `units`, `fromUnits`, `power` with constant exponent, `floor`, `ceiling`, `truncate`, `sign`, `scaleOf` [7.4, 9.5] — *`divide` and `rescale` are the two rounding instructions and `scaleOf` folds; the rest are runtime procedures whose names carry a `$`, which no identifier can contain, so `std` does not answer to names [9] does not define (abi §12.1). `power` on a `fixed` unrolls into charged multiplies rather than looping in the runtime: [8.4] prices a `fixed` multiply by limb count, so a loop would do that arithmetic uncharged and `power(b, 1000)` would cost one step. The rounding mode had **two** encodings — `almbe`'s 0-based and the artifact's 1-based — each consistent with its only reader until a third caller passed one through*
- [x] `char` as a code point; strings as `ref array of char`; `ord`, `chr` with `InvalidCharacter` — *the runtime allocates strings against a descriptor of its own, because a string `intStr` or `readLine` makes has no site in the program whose type could be read*
- [x] Call depth: `--depth` and `StackOverflow` counted in calls [8.5.2] — *`alm_enter` refuses before linking the frame, so the report names the procedure whose call was refused and the chain beneath it, not a frame that never existed (abi §3)*
- [x] Exception unwinding through frames, handlers and deferred calls, 1 step per frame [8.4] — *the per-frame step is emitted by `almbe` at the top of the `unwind` block and not lowered, because the failure edge is not in the block graph and there is no instruction on it to carry a charge (abi §12.2). Its status is deliberately not tested: parking there would leave a task idle with an exception half propagated. A failing deferred call replaces the exception on its way out [5.1], which is why `report::capture` has no “keep the first” guard: A-003's original record is kept by `reraise` emitting a branch and no call*
- [x] Report formatter [7.5]: `uncaught`/`failed` forms, module-qualified names, `evaluating:` source text, call chain, `parent: task N`, init form — *the `uncaught` form, pinned by `tests/conformance/run-report` against [7.5]'s own worked example, to standard error, exit 1. The `failed`, `parent:` and init forms are Phase 6*
- [ ] Exit statuses: 0, the `int` form 0–255 with `Overflow` on `return`, 1 for uncaught, 1 for undelivered failure — *0, the `int` form and 1 for uncaught are pinned by `run-exit-status`, `run-exit-overflow` and `run-report`; 256 is the case a truncating implementation gets wrong quietly, since it would exit 0. Undelivered failure needs tasks (Phase 6)*
- [x] Minimal round loop: per-task output buffer flushed at the boundary; reads complete at boundaries [8.3] — a program-wide round number starting at 1, advanced at each boundary by the number of refreshes the debt needs; a read parks first, so the input takes effect at a boundary as [8.3] step 9 requires. The counter is not an ABI symbol: nothing in a compiled program can read it until `sleepRounds` [9.6] and the replay log [8.7], both Phase 6. **Steps 1 (task-number order), 2–8 and 10 of the boundary need more than one task and are Phase 6's.**
- [x] `write`, `writeLine`, `writeErr`, `writeErrLine`, `readLine()` with `nil` at end of input [9.2] — *`readLine` flushes before it blocks, which is what a round boundary would have done; the per-round reading rule is Phase 6*
- [x] `intStr`, `strInt`, `fixedStr`, `strFixed`, `charStr`; number-text rules and `FormatError` [9.2] — *`strFixed` takes the statement's `rounded` flag, because [7.4] makes it one of the rounding steps and the runtime is where the lost digit is seen; `fixedStr` of an `int` is `intStr`, a scale-0 value having no fractional digits to write*
- [x] UTF-8 encode/decode at the edges with `BadEncoding` [9.2] — *one `decode` for every byte sequence that arrives as text and one check on the way out, so [7.5]'s two halves — "bytes read as text are not valid UTF-8, or text written contains a value that is not a Unicode code point" — are answered in one place each. `readLine` reads bytes and decodes rather than letting Rust's `read_line` fail, because that answers one `io::Error` for a disconnected pipe and for a stray `0x80`, and only one of those is the program's business. The write side substituted U+FFFD before this, which turns a value the program should hear about into output that merely looks wrong*
- [x] `assert` showing the source text of its condition [9] — *nothing in the runtime arranges the text: the frame's site is the argument's own expression, stored by the caller before the call, and the report reads it from the frame (abi §3)*
- [x] `args()`, per-task copy [9.1] — *`argc`/`argv` are kept by `main` from the C runtime, not read from `std::env`: this *is* the program's `main`, nothing has run Rust's start-up, and a silently empty argument list is the worst failure available. Decoding happens in `args` so an argument that is not UTF-8 raises `BadEncoding` to the program rather than at start-up where there is no task to raise in; a fresh array each call, since the result is an owning place and one object handed out twice would be released twice. Per-task is still one task until Phase 6*
- [x] Bit and wrap operations: `band`, `bor`, `bxor`, `bnot`, `wrapAdd`, `wrapSub`, `wrapMul`, `rotl`, `rotr`, `shl`, `shr` [9.5]
- [x] `abs`, `min`, `max`, `gcd` [9.5] — *`gcd` on unsigned magnitudes, so `gcd(i64::MIN, 0)` is `Overflow` rather than wrapping. `min` and `max` on `fixed` take "the larger scale of its operands", which the compiler computes and passes as a third argument — the reason these helpers are compiler-only names*
- [x] `hashInt`, `hashString` — FNV-1a exactly as specified, top bit cleared [9] — *pinned by known answers computed independently: the first version used a prime with one hex digit too many, which is a different function that returns plausible numbers for every input*
- [x] **M1: `Hello` runs as a native binary** — **done**
- [x] `lib/std/` in Alúma: `concat`, `stringcmp`, `stringEqual`, `substring`, `find`, `startsWith`, `endsWith`, `join`, `split`, `repeat`, `padLeft`, `padRight`, `trim` [9.4] — *`lib/std/std.alm`, found through `almc0 --std <dir>` and loaded before every other module. `--std` is separate from `--path` because `--path` defaults to the main module's directory, so a program sitting beside a `std.alm` would otherwise replace the standard library, and [4.1] says `std` "cannot be declared". Writing it found four bugs, three of them pre-existing: a library call inside an expression was refused with no diagnostic, a `tap array of T` selection was rejected by the verifier, a `tap` argument to a polymorphic built-in was passed as a raw tap word, and the run gate never closed the standard-input pipe*
- [x] `std` tests per style guide §14 — *`tests/conformance/std-tests/stdTest.alm`: a main module that checks with `assert` and returns 0, covering every procedure of [9.4] including each exception it raises. In the corpus rather than in `lib/`, so the gates run it like any other case*
- [x] Lowering a generic module's instances: one emitted module per instance, named `Generic$n`, with the arguments put into every type, exception and procedure it mentions [4.4] — *the generic module is checked once and emitted never; `types::substituted` is the one place the arguments go in, and lowering reads it for every type it takes out of the checker's facts. Five doc examples and `tests/conformance/run-generic-instances` turn on it. Writing it found four bugs, three pre-existing: a frame slot that is an inline aggregate was released as if it were a reference (abi §7 gained `alm_release_inline`), a `void` call discarding a result handed the callee a null `%out`, an aggregate owner was emptied with a pointer-wide `null`, and A-013's move order*
- [x] Procedure parameters [7.2]: the IR gained a `proc` type and `procof`, the only producer of a code address — *a parameter is an ordinary frame slot holding the address, so abi §5 needs no exception: the argument is a pointer to a place holding it, and the callee reads it with the two loads any parameter takes. The shape is in the type because `callp` names a place, and by then nothing else in the artifact says which procedure put an address there — so the verifier would have no way to check the call at all*
- [ ] **M2: every non-task doc example passes with its stated output and exit status** — *one example left: `012-shared-data`, which needs `share` emission and initialization [4.2]. That is filed under Phase 6, though the example is not a task example, so M2 now turns on a Phase 6 item*

## Phase 5 — Files and bytes (`almrt`)

- [x] `File` opaque type; `open` with `ModeRead`/`ModeWrite`/`ModeAppend`; `close` flushing
- [x] `stdin`, `stdout`, `stderr` per task
- [x] `readLine(f)`, `write(f,s)`, `writeLine(f,s)`, `readBytes(f,n)`, `writeBytes(f,a)` with the 0–255 rule
- [x] Timeout forms `readLine(f,t)`, `readBytes(f,n,t)`; `Timeout`; `NegativeSize` on a negative limit
  - `Timeout` itself rests on a readiness test, pinned in `almrt::file`'s tests against a
    connected socket: no corpus source stays open and silent, since the harness closes
    standard input and a file on disk is always ready.
- [x] `exists`, `delete`, `rename`, `mkdir`, `list` (sorted by code point, no `.`/`..`)
- [x] `FileNotFound`, `PermissionDenied`, `IOError`, use-after-close, `nil` use
  - `PermissionDenied` is mapped from the OS and has no corpus case: a test that creates an
    unreadable file passes or fails by who runs it, and under `root` it never raises.
- [x] Buffered writes emitted in task order at the boundary; deferred write failure surfacing as `IOError` on the next operation or `close`
- [x] Reads and path operations as boundary-completing outside events
- [x] Per-task `--handles` limit
  - The object table was charged to `--handles`, which [8.9] spends on files; it is bounded
    by `--memory` instead, since [8.4] gives every object a header unit.
- [x] Files closed in open order when a task ends, including files it was given
  - "the ones it was given" waits on `spawn` (Phase 6), which is the only way a `File`
    reaches another task [9.3].
- [x] Byte = one step and one size unit (A-014)

## Phase 6 — Concurrency (`almrt`) → **M3**

- [x] Task representation: thread, stack, heap, budget, state (D9) — one `TaskState` per
      task in a registry, reached by a thread-local pointer (ADR-017). The inbox is the
      messages slice's, and is the one field of this list not yet here.
- [x] Round barrier [8.3] — a condvar gate whose party is read fresh each round, not
      `std::sync::Barrier`, because steps 3 and 4 change it. Tested over parties of 1..=8
      and over a party that changes between rounds.
- [ ] Tasks run in any order with the same outcome [8.3] — the gate makes it possible; the
      randomized-interleaving property test is what would show it, and needs `spawn` and
      two tasks that can observe each other. Not claimed until then.
- [x] Round boundary, the ten steps, in order [8.3] — all ten exist and are walked in
      order; 2–9 are empty stubs naming the slice that fills them. The order is pinned by
      a test that transcribes [8.3]'s numbering by hand rather than reading `Step::ALL`.
- [x] Task numbering at the boundary, by creator number then creation order [8.1] — a
      reserved slot is not a number: the slot is whichever thread reached the counter
      first, the number is computed at step 4 by sorting. Both orders are tested, and so
      is the fact that two arrival orders give one numbering.
- [x] `--tasks` and `--total-memory`, checked at that same boundary and in that same
      order; a task over either limit is numbered and then fails with `OutOfMemory`,
      observed by its parent at `sync` (ADR-015) [8.1, 8.9] — `await`/`awaitChange` as
      delivery points arrive with their own slices.
- [ ] Over `--total-memory`, fail tasks in descending number order, so the initial task
      survives (ADR-015) — **half done.** A task created while the program is already at
      the cap is refused (`run-spawn-memory-limit`). Failing a task that is *running* is
      cancel, so the rest waits on the ending slice.
- [x] Step budget: refresh, cap, negative balances, idle repayment [8.4] — refreshed at
      step 10 for every task in the registry. A debt is repaid a round at a time by
      parking again, not by arithmetic on the round counter.
- [x] `sync()`, and the budget stop that is not an interruption point — `sync` is wired
      and parks through the repay loop, so a debt still costs its rounds. It being an
      *interruption* point is the ending slice's: nothing can be closing yet.
- [x] `--strict-steps`: `OutOfSteps`, balance reset to `N` [8.4] — the reset is what
      `tests/conformance/run-sync` turns into an observation.
- [x] Deep copy: the reachable set is a **tree** now (owners cannot alias or cycle, and a
      `tap` cannot be in a message type), so each object is copied once with no visited set
      [8.2, 7.6]. A copy is detached — its objects belong to no task's table and carry no
      handle — until step 5 adopts them into the receiver's. Mutation-tested: a shallow copy
      makes `run-message-tree` abort in `alm_release`. Views and shared references by
      identity wait on the view and `share` slices.
- [x] `send` to `task of R`, and `DeadTask` for a task that ended in an earlier round
      [8.2]. A send to a task that ends in *this* round discards the copy at step 5, as
      [8.2] says. `mailbox` waits on `self`, below. Not done: releasing the objects still
      sitting in an ended task's own queue — they are dropped, not released, which leaks
      until the process exits.
- [x] Queue memory charged to the **receiver** at step 5; a message that does not fit is
      discarded and its sender's next `sync`/`await` raises `OutOfMemory` [8.2, 8.5]. The
      per-task limits had to move into `TaskState::new`, since step 5 charges a task created
      by step 4 of the same boundary, before any thread of its own has run.
- [x] `receive` — never waits, answers `nil` on an empty queue, and the received root
      becomes the receiver's to own [8.2].
- [x] `await` blocks "until the first round in which one is" [8.2]: a loop around `receive`
      that parks once per round, and parks *before* it looks, because a message sent this
      round becomes receivable at step 5 of the boundary the park crosses. A child's failure
      and an owed exception also end the wait, which is [8.6]'s second delivery point. Not
      done: `Deadlock` [8.6], so an `await` that nothing can satisfy *and nothing will
      close* waits through empty rounds. `Closed` at this interruption point is done, and
      with it the two doc examples that loop on `await` for ever: both now run to the end and
      exit 0, and their `pending` markers are gone.
- [x] `self(queue)` [8.2] and `link(h)` [8.10] — both answer the handle word the argument
      already holds, since an `inbox`, a `mailbox` and a `task` are one word and differ only
      in what a program may do with them. [8.4] prices `link` at a step and gives `self` no
      row, which is right: `self` renames a value the task already has.
- [x] `replyTo(queue)` / `replyTo(queue, n)`, `answer(r, m)`, and the counter [8.2]. The
      cell is **program-wide**, not per task: "every copy refers to the same cell", and a
      copy can sit in a task that neither made it nor will answer it. The count is spent at
      the boundary and not at the call, because [8.2] settles a round's answers "in the order
      of the answering tasks' numbers and then of sending" — an order that does not exist
      until the round is over, so spending it at the call would let the thread that ran
      first decide which answer survives. Across rounds the call itself raises `DeadTask`.
- [x] A `reply` travels inside a message and is copied by identity [8.2].
- [ ] Two *tasks* answering one reply in the same round — the ordering and the surplus
      discard are implemented and unit-tested, but no corpus case has it: a reply has to
      reach a second task first, which needs it to cross in a message to one that can answer.
- [x] `spawn` itself: a body started in the round after the one it was spawned in, with a
      one-word handle [8.1]. It *was* an ordinary library call, on the grounds that abi
      §12's convention was the whole answer, as it is for `sync`. The arguments took that
      away: they need a descriptor each and a thunk per body, so `spawn` is now an
      instruction and ir §3.9 says why the earlier reasoning stopped holding.
- [x] `spawn` arguments [8.1]: plain data copied at the call, by the same walk a message
      uses, and adopted into the child's table at step 4 — the first moment the heap they
      belong to exists. A `mailbox`, a `reply` and a `view` pass as words, "copied by
      identity". The copy is at the *call* because [8.2] copies the graph "at the moment of
      the call": a copy deferred to the boundary would see the rest of the creator's round.
- [x] The `inbox` form of `start` [9.1] — the initial task has no `spawn` to have been bound
      at, so `alm_start` asks the runtime for its own inbox word (`alm_inbox`, abi §7).
- [x] `spawn`: moves of `File`/`Listener`/`publisher` with nothing moved on failure,
      `mailbox` holder registration, `DeadTask` refusal for marked or ended targets
      [8.1, 8.10]. Lowering reports each of the three resource types as not-yet-lowered,
      naming the move as what it waits for; a `mailbox` argument passes as a word today, so
      what is missing there is the *recording*, not the passing.
- [x] Handles: `send`, `link`, `cancel`, `awaitEnd`, `ended`, `closing`, `failed`, `disown`
      [8.10]. Every answer lives in the registry **slot**, not in the task: [8.10] asks
      `ended(h)` and `failed(h)` about a child that has ended, and [8.1] releases its heap
      "at the end of the round in which it ends", so a field of the state would be gone
      exactly when the questions start. "As of the start of the round" needs no snapshot:
      every field it reads is written at a boundary and nowhere else.
- [x] Holder graph and the task-number invariants; asserted in debug builds [8.10]. A
      `mailbox` argument carries its own kind through abi §12.4, because a mailbox and an
      `int` are both one word passed through and the holder graph is built from exactly the
      mailboxes. Recorded at step 4, since the holder is the *new* task; judged at the call,
      because "judged by the state at the start of the round" is what a running thread can
      see.
- [x] Cancel closure at the boundary; marked / closing / ended; waves [8.11]. The closure
      is a fixpoint because "a cancelled holder in turn cancels its own holders and
      descendants", and it keeps the two halves apart: "a finished task does not cancel its
      holders, so they continue". The closing wave is computed against one state and written
      after, so a parent that becomes closing in this wave cannot count as not-ended for one
      task and as closing for the next -- which would be a difference in the round a
      deferred call runs in.
- [x] `Closed` itself [8.11]: raised at an interruption point in a closing task -- `sync`,
      `await` and `awaitEnd` all ask before they do anything else -- sticky, because the test
      is the task's state and not a one-shot flag, and never raised inside a deferred call.
      That last exception is bit 2 of the task block's flags, which generated code sets
      around the whole deferred-call sequence: without it a closing task whose clean-up
      blocks raises `Closed` inside its own clean-up, for ever.
- [x] Ending order [8.11]: a task's own deferred calls run after everything it started has
      ended, and a task ends when they have run. Both halves needed something new. The wait
      is `alm.std.endChildren`, emitted in front of the sequence, because a body's deferred
      calls are emitted inline at its `ret` and nothing outside the body could run them
      later. And *finished* and *returned* had to become separate marks: a task is finished
      when its body returns, which is when the closure starts cancelling its descendants,
      and ready to end only once the clean-up that waited for them has itself run. Ending on
      `finished` alone had `awaitEnd(h)` answer before the parent's clean-up.
- [x] `Closed` leaving a body is a normal end and not a failure [8.11, 8.6]: no report, no
      delivery to the parent, no effect on the exit status. Cancel's whole point is that a
      task stopped on purpose is not a task that went wrong.
- [ ] New-work rule: `spawn` and `Net::accept` raise a catchable `Closed` in a marked task;
      `Net::connect` allowed [8.11] — **partly done.** `spawn` raises it; `Net` is the
      sockets slice's. No corpus case spawns from a task that is already marked.
- [ ] `Closed`'s precedence over a *ready* message, child or version [8.11] — the check
      precedes the queue and discards it, but no case yet has a receivable message waiting
      when the task becomes closing, and `awaitChange` does not exist.
- [x] Backstop: `--grace` counter over rounds the task ran; cumulative `--grace-time`;
      `Timeout` then stop; runtime closes files [8.11]. The stop is a `park` that never
      returns: an exception would run the deferred calls the backstop exists to skip, and a
      thread cannot be unwound from outside through `nounwind` generated frames. So a stopped
      task leaves the round's party like one that ended, and its thread blocks for ever. What
      it still owns is never released, which is a leak until the process exits -- and the
      alternative is running the clean-up that is being skipped. Listeners and publishers do
      not exist to be closed yet. Not done: [8.7]'s record of the budget's expiry as a timer
      event, which is Phase 7's, and no case yet puts a *closing* task into budget debt, which
      is the one state the counter must not count.
- [x] Failure handling: report at the boundary, single pending-failure slot,
      lowest-numbered child wins, delivery at `sync`/`await`, `failed`/`awaitEnd` as
      delivery, `disown`, undelivered → exit status 1 [8.6]. The report moved out of the
      failing task's own thread and into step 8, where [8.6] puts it, in the `failed` form
      with the `parent: task N` line -- it has to be there, because the report names the
      parent and because whether the task has even ended depends on children of its own.
      `awaitChange` waits on views. Undelivered is now per failure: a program-wide flag
      recorded only the last answer, so observing one child's failure cleared another's and
      a program with two, one seen and one not, exited 0.
- [x] `Deadlock` with its exact preconditions [8.6], at the end of a round, after every step
      that could still make a task runnable. Owed rather than raised: the tasks are parked,
      and the one to receive it is inside a blocking call that asks `deliver_to_self` the
      moment it wakes. `Parked::Blocked` is what tells `await` apart from a `sync` -- [8.6] is
      explicit that "a task that has merely yielded or used up its budget is runnable, so it
      prevents this". The outside-event precondition is only as real as `Parked::Outside`,
      which reads do not use yet.
- [ ] Standard input with several readers: the lowest-numbered blocked task receives an arriving line and the others stay blocked; a blocked reader is waiting for an outside event, so it prevents `Deadlock` [9.2, 8.6]
- [x] Program end: initial task finishes → whole tree closes → exit [8.6, 8.11]. It is
      marked finished *before* the wait, and that is what makes the wait terminate rather
      than hang: "if X is finished then every descendant of X is cancelled", so the closure
      cancels everything the program started and each task raises `Closed` at its next
      interruption point. A worker looping on `await` has no other way to stop. The grace
      backstop, for a task that ignores the closing state, is still open above.
- [x] Signals as boundary events: cancel of the initial task, status 130/143, second signal
      immediate [8.11, 9.6]. The handler stores two words and returns; step 7 turns the first
      into a `cancel` of slot 0 and the tree closes by [8.11]'s ordinary procedure, so a
      signal has no path through the shutdown of its own. A second signal `_exit`s from the
      handler with the *first* one's status. `main` now applies step 6's rule -- a `Closed`
      leaving the body is a normal end -- which `finish_task` already applied to every other
      task, and the initial task does not go through it.
      It also closes the hole the backstop left: slot 0's thread is the process's own, so for
      the initial task the stop is the exit itself, taken only when a signal is what made it
      closing. A finished initial task is still skipped, and that is the rule rather than an
      exception: its body has returned and it is waiting for children with backstops of their
      own (abi SS12.7).
- [ ] A signal reaches a task blocked in a read at that boundary [8.3 step 9]. Reads cross a
      boundary and then block in the operating system, so a signal arriving while a program
      waits on input is not applied until the read returns; a second signal is the way out
      meanwhile. The same gap as "reads block in place", and the same fix: reads that complete
      at the boundary, which is Phase 7's.
- [ ] A signal is "recorded with its round" for replay [8.11], [8.7]. One more outside event
      with nothing to record it, like the clock and the seed.
- [x] Views: `newView`, `publish` (snapshot, last-in-round wins, visible at the boundary), `latest`, `version`, `awaitChange`, `ended(v)` [8.12]
- [x] Version immutability; `ReadOnly` on writes through a version reference [8.12].
      Every object of a version carries `READ_ONLY_HANDLE` (-2) in its prefix, and the
      backend emits a load, a compare and a branch in front of every write *through a
      reference* -- a frame slot cannot be in a version, which is what keeps the check off
      every local assignment (abi SS12.5).
- [x] View charging: owner, reader in full, message-carried references, and the
      after-owner-ends charge to every task given the view [8.12]. Descriptor member kind 4
      is what lets the copy walk notice a `view` word inside a message, and spawn-argument
      kind 4 the same for a `spawn`.
- [x] `share` initialization: pseudo-task 0, depth-first module order, read-only copy into
      the shared region, `ReadOnly` on writes, the `BadContext` operation set,
      `--init-steps`/`--init-memory`/`--shared-memory`, init failure before round 1 [4.2].
      The region's copy is the *only* walk that carries a visited map: [4.2] requires
      sharing and cycles to survive where a message's reachable set is a tree. `Net`,
      `Net` is not in the `BadContext` guard because it does not exist yet; `sleep` and
      `sleepRounds` are in it now.
- [ ] An initializer's heap is given back when its pseudo-task ends [4.2]. The live count
      is reset for the next initializer but the objects are not freed: an initializer's own
      graph is unreachable once its result is sealed, and nothing walks it. Given back at
      process exit, like the other two.
- [ ] A version's storage is reclaimed when the last reader drops its reference [8.12].
      Given back at process exit instead. Releasing a read-only object is a no-op -- it has
      to be, or the first reader to overwrite its variable would take the version from every
      other -- so nothing tells the runtime when the last reader is done. The *charging* of
      [8.12] is exact; only the reclamation is late (abi SS12.5).
- [ ] An ended task's queued messages are released rather than dropped [8.3 step 3]. The
      queue is drained at the boundary, but a queue holds roots and the descriptor of each
      message's type is the *receiver's* code's, so the objects cannot be walked from there.
      Also given back at process exit.
- [x] `now()` sampled once per round; `sleep`; `round()`; `sleepRounds`; the waiting rules
      [9.6]. The clock is read at step 10 and once before round 1, and nowhere else a
      program can see. Both sleeps park and loop, so each is an interruption point. The one
      wait on the clock is step 9's, and only when every live task is blocked with a sleeper
      due and nobody in `sleepRounds` (abi SS12.6).
- [x] `random(n)` per the pinned algorithm, per task, from seed + task number (D12). The
      stream is seeded lazily, on the first draw, because the task number it is a function
      of is assigned at a boundary and the state exists from the `spawn`. Initializers draw
      from pseudo-task 0's stream, held apart from the initial task's.
- [ ] "The clock value of each round and the seed are outside events and are recorded for
      replay (8.7)" [9.6]. Both are sampled in one place each, which is what makes recording
      them possible, but nothing records them: the log is Phase 7's. `round()` is explicitly
      *not* recorded -- "It is derived from the run" -- and neither is the expiry of a grace
      budget [8.7], which is the same gap from the backstop slice.
- [x] Property test: same program, many runs, randomized thread scheduling, identical output.
      Many runs alone do not test it: with step 1's sort dropped, ten plain runs of
      `run-output-order` all gave the same wrong answer and three jitter seeds in ten gave a
      different one. So the runtime has an `ALM_JITTER=<seed>` hook -- a yield or a short
      sleep at the six points where two tasks can race for an ordering the boundary fixes
      elsewhere: the gate, `send`, `answer`, `publish`, `spawn`, and a task body's first
      instruction. An environment variable and not an option, because [8.4] makes the options
      part of the program's identity and this must not be part of anything's.
- [x] Property test: `--strict-steps` with a sweep of `--steps` values gives identical results
      (D14). 98 programs at three budgets, 194 comparisons. The option is the whole
      precondition and it is load-bearing: dropping it from the sweep fails, because
      `run-grace-counter` needs the budget *stop* to advance [8.11]'s counter and at a
      hundred-million-step budget the task never yields.
- [ ] **M3: all task, view, store/client, shared-data and echo-server examples pass**

## Phase 7 — `Net` and replay (`almrt`) → **M4**

- [ ] `Net::Listener`, `Net::listen` with `AddressInUse`, `Net::close`
- [ ] `Net::accept` (+ timeout form) as new work interruptible by `Closed`; unaccepted connections left alone
- [ ] `Net::connect` (+ timeout form), allowed in marked tasks
- [ ] Connections as two `File` halves; moves; runtime closes what a task owns
- [ ] `--socket-buffer` per half; writes sent at the boundary; a full buffer blocks only the writing task
- [ ] `ConnectionRefused`, `ConnectionReset`, `Unreachable`, `IOError`, `Timeout`, `NegativeSize`
- [ ] Record: every outside event with the round it took effect in, per ADR-010 [8.7]
- [ ] Log header: all compiler options + seed; refuse a mismatched binary
- [ ] Replay mode: no network, reads from the log, writes discarded, accepts/connects/timeouts/clock/seed from the log
- [ ] **M4: a recorded echo-server run replays byte-identically**

## Phase 8 — Hardening (continuous from Phase 2)

- [ ] A negative test for every compile error the spec names
- [ ] A test for every predefined exception in the table [7.5]
- [ ] Conformance matrix complete and checked in CI
- [ ] Lexer/parser fuzzing
- [ ] `-O0`/`-O2` differential sweeps over the whole corpus (D13.2)
- [ ] `almc0`-vs-`almc` IR differentials once Phase 10 starts (D13.1)
- [ ] Randomized thread-interleaving tests asserting identical output
- [ ] Spec amendments logged in `documentation/amendments.md` as they are found

## Phase 9 — `support/` in Alúma `(par with 6)` → **M5**

- [ ] `Vec(T)`: copy-grow over `new(array of T, n)`, insertion order
- [ ] `Map(K, V, equal, hash)` with `hashString`/`hashInt`, insertion-order iteration
- [ ] `Set(T, equal, hash)`
- [ ] `Builder`: string building without quadratic concat
- [ ] `Sort(T, less)`
- [ ] `Decimal`: arbitrary-precision decimal over `ref array of int`, base 10^9, for constant folding (plan §2.6)
- [ ] A `*Test` module for each, per style guide §13
- [ ] **M5: `support/` complete and tested**

## Phase 10 — `almc`: the compiler in Alúma → **M6**

- [ ] `Ctx` record design: sources, interned strings, modules, symbols, types, diagnostics (plan §6)
- [ ] Node-kind `enum` tags + constructor procedures per kind; `else raise Internal` on every dispatch
- [ ] Id-based symbol and type identity (no `=` on reference data)
- [ ] Lexer in Alúma; differential test: identical token streams on the whole corpus
- [ ] Parser in Alúma; AST dump format; differential test: identical dumps
- [ ] Decide per pass: deep recursion vs an explicit `Vec` stack, given `--depth`
- [ ] Semantics in Alúma; differential test: identical diagnostics, text and order
- [ ] Lowering in Alúma; differential test: **byte-identical canonical IR** on the whole corpus
- [ ] Driver: `args()`-based option parsing for all of [8.9] (no environment variables exist [12.3])
- [ ] Measure `almc`'s own step and memory use; set the `--memory`/`--steps` it needs
- [ ] **M6: `almc`, compiled by `almc0` and linked by `almbe`, compiles `Hello` correctly**

## Phase 11 — Bootstrap closure → **M7**, **M8**

- [ ] `almc0` + source → `almc.1.ir`
- [ ] `almc.1` + source → `almc.2.ir`
- [ ] `almc.2` + source → `almc.3.ir`
- [ ] Assert `almc.2.ir == almc.3.ir` byte for byte — **M7: self-hosting**
- [ ] Check `almc.1.ir == almc.2.ir`; if it differs, diff stage1 vs stage2 to locate the divergence
- [ ] Whole conformance suite green under `almc.2` as well as `almc0`
- [ ] Check in `almc.2.ir` as the seed, with the rebuild-from-`almc0` procedure documented
- [ ] CI job: reproduce the full bootstrap from a clean checkout — **M8**

## Phase 12 — After self-hosting → **M9**

- [ ] Freeze `almc0`: no new features, kept as the front-end differential oracle — **M9**
- [ ] Compile-time and runtime performance, with `almc` compiling itself as the benchmark
- [ ] Diagnostic quality and parser error recovery
- [ ] Formatter enforcing style guide §2–§3
- [ ] Measure and set the open constants: copy price, `--grace`, `--grace-time`, `--socket-buffer`, `--handles` [12.12]
- [ ] Port `almbe` to Alúma (textual `.ll` emission is just text) for full closure, with a shell driver running `clang`
- [ ] Further targets beyond x86-64 Linux
- [ ] Deferred language items [12], each as its own spec amendment + ADR: collections into `std`, character classification, typed enumerations, `select`, taps, checkpoint/restore, TLS and datagrams, shell interop, more file operations
