# Open questions

Decisions I took while you were away that you may want to overrule, and questions that
did not justify stopping work. Newest last. Nothing here blocks progress — each entry
says what I did so that the answer is a change, not a start.

Spec *ambiguities* go in `documentation/amendments.md` instead: those are things the
reference does not settle and the implementation had to. This file is for choices that
are mine rather than the language's.

---

## 1. Branch name is stale

`phase-1-lexer` now holds the whole of Phase 1 and the start of Phase 2. I have kept
committing to it rather than opening a PR per phase, since you merged #1 yourself and I
did not want to leave a trail of unmerged branches. Say if you would rather have one
branch per phase, or a PR now.

***Answer***: open a pr after phase 2 is complete.

*Done*: PR #2, opened with Phase 2 at 32 of 35 and the three remaining items named in
the description. All eight checks pass. Not merged.

## 2. A local may shadow a module-level name

[4.1] says a parameter or local hides a *library* name "in the same way" as a top-level
declaration does, and says nothing about shadowing the module's own declarations. I
allow it: `const Size is 10;` and a parameter named `Size` coexist, the parameter
winning inside its procedure. The alternative — making it an error — is also defensible,
and `style_guide.md` may have a view. A test pins the current behaviour
(`resolve.rs::a_parameter_or_local_shadows_a_module_name_inside_its_procedure`), so
changing it is a one-line change plus that test. 

***Answer***: You may not redeclare module scoped values, since diffrentiation becomes undignified

*Done*: a parameter or local that repeats a module-level name — including an imported
module's name, which occupies the namespace [4.1] — is now an error naming the
declaration it clashes with. A *library* name may still be hidden, which [4.1] allows
in so many words, except for the unhidable list. Pinned by
`resolve.rs::a_parameter_or_local_may_not_repeat_a_module_level_name`.


## 3. A local may not repeat a parameter's name

Nothing in the reference says whether `proc f(a: int) var a: int;` is an error. I report
it, on the grounds that it can only be a mistake. Tell me if you would rather it were
allowed (the local shadowing the parameter). 

***Answer***: Correct Call

*Done*: unchanged, now with your reasoning recorded alongside it.

## 4. A procedure call is not a constant expression

[4] says constants are "compile-time constant expressions" without saying which calls,
if any, fold. `strFixed`'s `k` and `power`'s exponent are *described* as constant
expressions, but that is about their arguments, not about the calls themselves being
foldable. I reject every call in a constant expression, with a message saying why.

That is the direction that cannot be wrong later: allowing a call now and discovering
the reference meant otherwise would break programs that rely on it, while allowing more
folding later breaks nothing. If you want `power(2, 10)` or `strFixed("1.5", 2)` to fold,
say so and it is a contained change in `consts.rs`.

***Answer***: no — constants would have to rely on running data that way, which is a
massive problem.

*Done*: unchanged in behaviour, but promoted from my choice to a language rule, because
your reason is the general one: a constant whose value comes from executing something is
not fixed by the program text. Written up as amendment A-004 in
`documentation/amendments.md`, which is where `almc` will have to match it in Phase 10,
and the diagnostic now gives the reason rather than only the rule.

## 5. An inexact constant division is rejected outright

A division is a rounding step, and losing a non-zero digit at one raises
`LostPrecision` unless the statement says `rounded` [7.4]. A `const` declaration has no
`rounded`, so `const X is 1v00 / 3v00;` cannot be written at all — the compiler rejects
it and suggests writing the value out or using `divide(a, b, k, mode)`. I believe that
follows from the spec rather than being a choice, but it is the kind of thing worth a
second opinion, since the alternative reading is that a constant simply rounds.
***Answer***: Correct.

## 6. Type graph decisions (for the record, no answer needed unless you disagree)

- A named *reference* type (`type Name is String;`) carries **no tag**. [7.4] gives the
  tag rules for "named number types" and says every other operation gives an untagged
  result, so I read tags as a property of `int` and `fixed` types only. `tag()` returns
  `None` for `type Name is String;`.
- A `fixed` precision over 1,000,000 digits is refused. [7.4] says `p` has "no upper
  limit", and nothing a program can notice is limited — the bound exists because a
  scale is held in a `u32`, and casting an `i64` constant straight into one wrapped
  (`fixed(5000000000, 5000000000)` became a narrow type). The message says it is this
  compiler's limit, not the language's. 
  
  [**Critique**]: this should be overrideable and set as a compiler option, and rust allows u128s which would work if we did it in advance.

  *Done, half of it*: it is now the `--max-digits` option, default 1,000,000, and the
  diagnostic names it ("raise `--max-digits` if you need more ([7.4] sets no limit of
  its own)"). [8.9] permits this: "the option names and defaults below are the standard
  ones; an implementation may offer others". It is deliberately **not** part of the
  program's identity, unlike [8.9]'s own options: it decides whether the program
  compiles, not how it runs, so a replay does not need it and two binaries built with
  different limits are the same program.

  *Not done — the `u128` half, and I think it should not be*: the option is capped at
  `u32::MAX` because a *scale* is held in a `u32`. Widening that to `u128` would not
  raise the real ceiling, because the ceiling is memory, not the counter. A scale is a
  count of fractional digits, and the digits have to exist: at `u32::MAX` fractional
  digits one number needs about half a gibibyte of limbs, and a `u128` scale would
  describe numbers needing more memory than addressable. Meanwhile every `Decimal` and
  every `fixed` type in the compiler would carry 16 bytes of scale instead of 4, on a
  structure that the IR serialises and that Phase 10 compares byte for byte.

  If the worry is that `u32` is visible in the language, it is not: `--max-digits`
  defaults to a million, and a program asking for more gets a diagnostic naming the
  option rather than a wrapped type. Say the word if you still want `u128` and I will
  change it — it is a type alias and a handful of casts.

  ***Answer***: this became moot for `almc` since we self-host on LLVM directly now.

  *Done, and the conclusion stands but one of my two reasons does not.* You are right
  that the question dissolves, and the route is sharper than the one I argued. **`almc`
  has no `u32` to choose.** A scale in the self-hosted compiler is an Alúma `int` —
  checked 64-bit signed [7.3] — because the language has no unsigned 64-bit type at all
  (`byte` is the only unsigned one [7.3]). So `u128` is not merely unnecessary in `almc`:
  it is **unrepresentable** there. A host-language width cannot be part of the language's
  answer to anything.

  My second reason — 16 bytes of scale in a structure the fixpoint test compares byte for
  byte — was wrong for a reason worth recording: the artifact is a *serialized* form
  (ADR-008), and a scale written as digits or as a varint does not carry its in-memory
  width at all. The first reason, that the ceiling is memory rather than the counter,
  survives untouched.

  **What this does change.** The cap has to be a *stated constant shared by both
  compilers*, not a consequence of the host type. If `almc0` capped at `u32::MAX` because
  a `u32` holds the scale, while `almc` capped at `i64::MAX` because an `int` does, then
  `fixed(p, 5000000000)` would be accepted by one compiler and rejected by the other — a
  differential divergence produced by nothing in the source. `--max-digits` already makes
  the limit explicit and names itself in the diagnostic, so the fix is to make its
  **maximum** normative too, in `documentation/ir.md`, rather than leaving it to whatever
  each host can hold. Recorded as a Phase 3 item.

- An import chain deeper than 400 modules is refused, for the same reason [8.5.2] makes
  `StackOverflow` a checked exception rather than letting the machine stack decide: the
  loader recurses per module, and a 20,000-module chain aborted the compiler. A
  diagnostic beats a signal.

## 7. A `rounded` assignment that rounds more than once is a warning

[7.4] rounds once when the right-hand side *is* a single division or a single
`strFixed`, `divide` or `rescale` call without a mode, and otherwise rounds at every
step and again at the assignment, "which can differ from rounding once".
`justification.md` §3 lists this as a known weakness and records that making the
multi-step case a compile error "was not adopted; it is listed as a candidate".

So the statement is legal and surprising. I report a **warning** naming each step, with
a note saying how to round once deliberately:

```
x := rounded a / b + 1v00;
    ^ warning: this `rounded` assignment rounds 2 times: once at each rounding step on
      the right-hand side, and again at the assignment [7.4]
```

Three reasons for a warning rather than silence or an error. Silence hides the one thing
the design is known to get wrong, in the language built for money. An error would reject
a program the reference permits, which is not mine to do. And a warning costs nothing to
withdraw if the candidate in `justification.md` §3 is adopted: it becomes an error, and
the test that pins it changes one word.

The conformance harness has no `#!warning` annotation, so this is pinned by
`check.rs::a_rounded_assignment_that_rounds_twice_says_so` rather than by a test under
`tests/conformance/`. If you want warnings in the harness, that is a small addition to
`almtest::manifest` and I will make it when something else needs one.

***Answer***: 7 is great, add the warning to the testing rig (and who knows, we may run
into more things like this).

*Done.* The warning stays, and the harness now reads warnings:

- `#!warning[: text]` alongside `#!error`, and unlike `#!error` it is compatible with
  **every** mode — a warning leaves the program compiling and running, so a `run` or
  `compile-ok` test may carry one.
- **Severity is matched, not ignored.** An `#!error` is not satisfied by a warning on
  that line and a `#!warning` is not satisfied by an error, because those are the two
  ways a rule silently changes strength. When they disagree the failure names what was
  reported instead.
- `mode = compile-ok` no longer requires standard error to be *empty*; it requires every
  diagnostic to be annotated. That part was a latent trap of the kind you anticipated:
  the first warning to fire on a documented example would have failed its test with
  "compiled, but reported:" and no indication that a warning was the point.
- A `compile-error` test still needs at least one `#!error` or a `[diagnostics]`
  section: warnings alone do not count as asserting a rejection.

First user: `tests/conformance/check-double-rounding`, a `compile-ok` test in which four
statements warn and five do not. It pins the counts (2, 3, 2, 2), the single-rounding
cases that stay silent, and that `divide` *with* a mode is not a rounding step at all.

## 8. `scaleOf` cannot supply a scale, which is all it is for

[9.5] says `scaleOf(x)` gives "the scale of the `fixed` expression `x`, as a constant
`int`". Amendment A-004 — your ruling, in your words, that "constants would have to rely
on running data that way" — says no call folds. The two meet badly, because the only
places a scale is wanted are exactly the places that demand a constant:

```
w := rescale(a, scaleOf(b));     # rejected today: `scaleOf(b)` is a call
const Places is scaleOf(1v50);   # rejected today, same reason
```

Current behaviour: `scaleOf(a)` is an `int` wherever an `int` may be written, and is
rejected wherever a *constant* is required. So it type-checks and is nearly useless.

I did not fold it, because A-004 is a decision of yours and this is not the obvious
exception to it. But I think it is the exception, for the reason A-004 itself gives. A
constant must be fixed by the program text; `scaleOf(x)` is fixed by the program text,
because it reads `x`'s **type**, which the compiler knows without executing anything. It
is a query about the program, not a call into the library — closer to a `sizeof` than to
`power(2, 10)`. `almc` and `almc0` can agree on it without agreeing about any library
code, which was A-004's other reason.

If you agree, the change is: `consts.rs` folds `scaleOf` of a constant expression (it
has the scale already, on `ConstValue::Fixed`), and folding `scaleOf` of a *variable*
additionally needs the type graph, which the constant evaluator runs before — so that
half is a reordering and should be a separate decision. Say which of the two you want
and I will write it up as an amendment to A-004 rather than a reversal of it.

***Answer***: your interpretation of 8 is fine.

*Done, both halves, and no reordering was needed.* `scaleOf` folds, written up as an
amendment **to** A-004 rather than a reversal of it — the test A-004 states is the reason
it may fold.

The variable case did not need the passes reordered. The constant evaluator takes a hook
for `scaleOf`; during the constant pass the hook answers nothing and a constant argument
is folded from its own scale, while the checker — which has the type graph — passes a
hook that answers for any typed expression. So `rescale(a, scaleOf(b))` and
`const Places is scaleOf(1v50)` both work, with one rule and no duplicated logic.

Two things fell out of writing it:

- **The scale's *value* is not observable in the checker at all.** A `fixed` of any scale
  may be assigned to a `fixed` of any other — that is a rounding step, `LostPrecision` at
  run time [7.4] — so no accept/reject test can tell scale 4 from scale 0. It is pinned
  directly at `types.rs::Types::scale_of` instead, and Phase 3 lowering is its first real
  user.
- **A `share` read typed as `Unknown`**, so every field, index and arithmetic use of a
  shared value went unchecked. The code said it was waiting for the signature table,
  which now exists, so `sig.rs` carries share types and `check.rs` reads them.

## 9. A procedure cannot return one of its own string arguments

***Answer***: settled as **amendment A-010** — the parameter position is non-owning in
both directions. The user's instruction was to read the answer off the language's own
character rather than to ask, and the character is unambiguous here: the language removes
inconsistencies instead of adding exceptions, and this was an inconsistency, not a missing
feature.

*Done*: `almc0::check::argument` admits both directions; `almc0::lower` emits `taken` or
the new `borrow` instruction into a borrowing temporary; `ir::Slot::borrows` is the third
state the slot map needed; [7.2], [7.6] and [8.4] are corrected, and both `max` examples
now declare a `tap array of char` result. The compile that these two doc cases were
blocked on now succeeds, and the known-conflict list they were on is gone from
`tests/lowering.rs`.

**Status: resolved.** The record below is what the decision was made from.

The borrow clauses (A-009) and the reference's own examples contradict each other, in a
shape that is not a corner case. [11] "Hiding a library name", repeated in `guide.md` §10:

```
proc max(a: String, b: String): String
begin
  if stringcmp(a, b) >= 0 then
    return a;
  end;
  return b;
end;
```

`String` is `ref array of char` [3.4], so `a` and `b` are `ref` parameters, which [7.2]
makes **borrows**, and the same section says a borrow "cannot be returned". The example
is six lines long and does exactly the thing that is forbidden.

**It is not a wording slip.** Returning a borrow as a `ref` cannot be made safe. The
caller may assign the result to an owning local, which would give one object two owners;
and a `ref` carries no generation, so a stale one is undefined behaviour, which goal 2
forbids outright. `tap` exists precisely because a non-owning reference needs a
generation to fail safely with `StaleTap`.

So the rule is right and the example is wrong — but "the example is wrong" is not a
resolution, because *selecting among your reference arguments and returning one* is
ubiquitous, and every read-only string procedure in `std` has this shape.

**The diagnosis, sharpened.** This and A-009 are the same mistake made twice: treating
`ref` as uniformly owning, when [7.2] says in plain words that **a parameter does not
own**. A-009 was the over-application on the way *out* (a borrow reaching an owning
place). This is the over-application on the way *in* — and there is a third, which is
what actually blocks the example:

```
touch(t);   # t: tap Cell, touch(c: ref Cell)
→ error: argument 1 is tap Cell, and the parameter is ref Cell [7.2]
```

A `tap` cannot be given to a `ref` parameter. The stated reason is the aliasing rule —
"a variable argument is an alias for the caller's variable, so its type must match
exactly" — but the underlying refusal is [7.6]'s "a `tap` does not own, so it cannot
become an owner". **A `ref` parameter is not an owner.** So the refusal is about a
property the target does not have, exactly as in A-009.

That third case is why "just write the tap form" does not work today: the moment anything
returns a `tap array of char`, no procedure in `std` will accept it, because every one of
them takes `String`.

**What I suggest: one sentence of language, one convention.**

1. **A `tap T` argument may be given to a `ref T` parameter.** It is converted into a
   borrowing temporary — which is not a new mechanism, it is [7.2]'s own rule that "an
   argument that is not a variable is evaluated into a temporary, and the temporary is
   what is aliased". The tap is checked for staleness once, at the call, raising
   `StaleTap`; one step, the same as any tap dereference [8.4]. The temporary **does not
   own**, so nothing is released when it goes out of scope.

   Sound because the object cannot be released for the duration of the call: the caller
   holds the owner and does not run, and the callee has no operation that releases
   through a borrow.

2. **A procedure that returns a reference it did not create declares a `tap` result.**
   `max` becomes `proc max(a: String, b: String): tap array of char` — the *parameters do
   not change*, because with (1) a `ref` parameter is the more permissive form and still
   accepts everything. Only the result type moves.

**Why this and not the library rewrite I suggested first.** My earlier note said read-only
parameters should be `tap`, giving the library a second string type (`Text`) and changing
`len`, `concat`, `stringcmp`, `writeLine` and the rest. That is the wrong way round. With
(1), a `ref` parameter accepts both a `ref` and a `tap`, so it is already the permissive
one; converting the library to taps would make every signature longer, split `String` in
two in the API, and buy nothing. Under (1) the library's signatures do not change at all,
and the only edits are the two doc examples' result types.

**Why not the obvious alternatives.**

- *Let a `ref` result return a borrow, the result being a borrow in the caller.* Needs
  lifetimes, which is a different language, or a generation on every `ref`, which is the
  cost `tap` exists to avoid paying everywhere.
- *Make the parameter and result positions both non-owning, so `ref` means `tap` there
  and [7.2]'s clauses vanish.* Tempting, and it dies on factories: `proc make(): ref Cell`
  must transfer ownership while `max(...)` must not, and `ref Cell` cannot say which. The
  language already has the two spellings and they are already in the right place.
- *Make `String` a tap.* A string literal is a fresh owning array [3.4]; a `String`
  variable would then reference something nothing owns.

**The one wart, stated plainly.** Under (1), `f(t)` and `f(x)` differ when `f` assigns to
its parameter: with a `tap` argument the assignment reaches the temporary, not the
caller's variable, because the two types are not the same storage. This is [7.2]'s
existing behaviour for non-variable arguments, not a new exception — but it is a case
where a *variable* argument is not an alias, and [7.2] currently promises that it always
is. That sentence needs the exception added. For a parameter the callee only reads, which
is nearly all of them, it makes no difference.

**Cost.** Two doc examples change one word each; `std`'s signatures do not change;
`almc0` needs the argument rule widened in one place (where the error above is raised)
and a `StaleTap` check emitted at such a call; [7.2], [7.6] and [8.4] each gain a
sentence. No program that compiles today stops compiling — (1) is purely permissive.

**What is true in the tree meanwhile.** The two doc cases are named in
`src/almc0/tests/lowering.rs` as known conflicts, so the lowering gate stays green and
the conflict stays visible with its reason attached rather than being quietly edited
away. Nothing in the compiler assumes an answer.
