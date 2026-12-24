# Amendments

Places where implementing the language forced a decision the Language Reference does
not settle: an ambiguity, a conflict between its prose and its grammar, or a rule the
implementation found to be unworkable as written. Each entry states the decision taken
and where it is implemented, so that the reference can be corrected deliberately rather
than drifting to match the code.

An entry here is **not** a licence to diverge. It is a record that a divergence exists.

Four defects found in the memory model are *not* recorded here, because they were not
ambiguities: the reference was wrong, and it has been corrected. They were the live-size
definition by reachability, uncounted frames, `fixed` intermediates priced in steps but
not in units, and the absence of any limit on the number of tasks. The corrections are
[1] goal 2, [3.2], [3.3], [3.5], [7.2], [7.3], [7.5], [7.6], [8.1], [8.2], [8.4], [8.5],
[8.9], [8.12], [9.3], [10] and [12] in the reference, with the reasoning in ADR-004,
ADR-015 and ADR-016. A-007 below records the one part of that work that *is* a divergence
from a rule the reference still states elsewhere.

| # | Subject | Status |
|---|---|---|
| A-001 | Hexadecimal digits in a `fixed` literal | decided |
| A-002 | `--seed` is not fixed at compile time | decided |
| A-003 | Which raise point a bare re-`raise` reports | decided |
| A-004 | A procedure call is not a constant expression | decided |
| A-005 | Assignment compatibility of a named type | decided |
| A-006 | `_` keeps the tag of a named number type | decided |
| A-007 | `tap` is a weak reference, which [8.5.4] forbade | decided |
| A-008 | An instance import between two members breaks their group | decided |

---

## A-001 — Hexadecimal digits in a `fixed` literal

**Where.** [2] and the grammar in [10].

**The conflict.** The prose in [2] gives a fixed literal as "digits `v` digits", and its
example is `12v50`. The grammar in [10] has

```
fixedlit    = number "v" number .
number      = digit { digit } | "0x" hexdigit { hexdigit } .
```

and `number` admits hexadecimal, so the grammar accepts `0xFFv10` and `12v0xA` while
the prose does not.

**Decision.** The prose governs: **a fixed literal is decimal digits, `v`, decimal
digits.** `0xFFv10` is a compile error.

**Why.** The scale of a fixed literal is "the number of digits after `v`" [2], which is
a decimal notion — `0v0A` would have to mean scale 2 with the value 10/100, and the
whole point of `fixed` is that the written form is the value. Hexadecimal exists in the
language for bit patterns in `int`, where there is no scale.

**Consequence for the reference.** `fixedlit` should read
`fixedlit = digit { digit } "v" digit { digit } .`

**Implemented in.** The lexer, Phase 1. A negative test pins `0xFFv10`.

---

## A-002 — `--seed` is not fixed at compile time

**Where.** [8.9], and [8.7] for replay.

**The conflict.** [8.9] opens by saying its options "are fixed when the program is
compiled and are part of the program's identity, so a replay uses the same values", and
then gives `--seed`'s default as "chosen from the operating system and recorded". A
value chosen from the operating system cannot have been fixed when the program was
compiled, and "and recorded" only makes sense for something chosen per run.

**Decision.** The seed is **bound at startup, and always recorded**:

- `--seed N` given: the value is baked into the binary and is part of its identity. Every
  run uses it.
- `--seed` not given: the runtime draws a seed at startup and writes it to the replay log
  as a record. The binary's identity carries `seed=os`, not a value.

Every other option in [8.9] is fixed at compile time as the text says.

**Why.** It is the only reading under which both halves of the sentence are true, and it
is the one that makes replay work: a recording and its replay have the same identity
string, and the drawn value travels in the log where the other outside events are.

**Consequence for the reference.** [8.9] should exempt `--seed` from the opening
sentence, and say that an unspecified seed is drawn at startup and recorded.

**Implemented in.** `alm-core::options` (`Seed::FromOs` / `Seed::Fixed`, and
`Options::identity`). ADR-010 and ADR-012.

---

## A-003 — Which raise point a bare re-`raise` reports

**Where.** [7.5] (the report format) and [5.1] (`raise` with no exception name).

**The gap.** [5.1] allows a handler to re-raise the exception it caught with a bare
`raise`. [7.5] says the report's first line names "the procedure that raised" and its
second "the source text of the expression or statement being evaluated at that point
(for an explicit `raise`, the `raise` statement)". After a bare re-`raise` there are two
candidates — the original fault, and the `raise` in the handler — and the reference does
not say which is reported.

**Decision.** The report names the **original** raise point: the procedure, site and call
chain captured when the exception was first raised. A bare re-`raise` does not replace
them.

**Why.** It is the useful answer — the original site is where the fault is — and it falls
out of the implementation for nothing: the report record is captured at the raise, before
unwinding pops the frames (`ir.md` §6.3), so a bare re-`raise` simply keeps the record it
is already carrying. Reporting the handler's `raise` instead would mean capturing a
second record and discarding the first, which is both more work and less informative.

Note that a `raise` naming an exception explicitly is a *new* exception even if it names
the same one, and gets a new record. Only the bare form is affected.

**Consequence for the reference.** [7.5] should add that a bare re-`raise` reports the
original raise point and chain.

**Implemented in.** `documentation/ir.md` §6.3, ADR-006. Phase 3 lowering and Phase 4
report formatting.

---

## A-004 — A procedure call is not a constant expression

**Where.** [4] ("Constants are compile-time constant expressions"), the grammar of [10],
and the three places that require a constant *argument*: `strFixed(s, k)` [9.2],
`divide(a, b, k)` and `rescale(x, k)` [7.4], and `power`'s exponent [9.5].

**The gap.** The grammar puts calls inside `expr`, so `const Limit is power(2, 10);`
parses. [4] says a constant is a "compile-time constant expression" without saying
whether a call is one. The three requirements above are about arguments being constant,
not about calls folding, so nothing settles it either way.

**Decision.** A procedure call is **not** a constant expression. Every call in a
constant position is a compile error, including a call of a library procedure whose
arguments are all constants.

**Why.** A constant must be determined by the program text alone. If a call could
appear, a constant's value would come from *executing* something — the library's
semantics, or a user procedure's body — and the compiler would have to agree with the
runtime about that execution to agree about the constant. Two consequences follow, and
both are worse than the inconvenience this rule causes:

- A constant would depend on run-time behaviour to be known at compile time, which is
  the opposite of what "compile-time constant" means. Sizes [4] and the `p` and `s` of
  a `fixed` type [7.4] are constants precisely so that a type is fixed by the source.
- `almc` and `almc0` are compared on byte-identical IR (ADR-013.1), so any folding rule
  is a rule both must implement identically. A folding rule that reaches into the
  library makes the IR depend on two implementations of the library agreeing, which is
  a far larger surface than the front end the differential is meant to cover.

**What it costs.** `type Buf is array [power(2, 10)] of int;` must be written with a
named constant: `const Size is 1024; type Buf is array [Size] of int;`. No example in
the reference, the guide or the style guide puts a call in a constant — the only two
constant declarations in all three documents are `const Size is 100;` and
`const Keep is 64;` — so nothing existing is affected.

**The direction is deliberate.** Permitting more folding later breaks no program that
can be written today; retracting permission would break every program that relied on
it. If a case for folding a named set of pure built-ins ever arises, it is an amendment
of its own with that set written out.

**`scaleOf` is the one exception, and it follows from this rule rather than against
it.** [9.5] defines `scaleOf(x)` as "the scale of the `fixed` expression `x`, **as a
constant `int`**", and the only places a scale is wanted — the `k` of `divide`,
`rescale`, `strFixed` and `fromUnits`, and a `const` — are exactly the places that
require a constant. Read strictly, this rule made `scaleOf` type-check everywhere and
be usable nowhere.

It folds because of the test this rule states, not despite it: `scaleOf(x)` reads `x`'s
**type**, which the program text fixes and the compiler knows without executing
anything. It is a question about the program, not a call into the library. Both reasons
above are satisfied — the value is known at compile time by construction, and the two
compilers can agree on it without agreeing about any library code, because no library
code is involved.

Its argument is *not* restricted to a constant: `scaleOf` of a variable is the useful
case (`rescale(a, scaleOf(b))`), and the scale of a variable is a property of its
declaration. A module that declares its own `scaleOf` hides the library's [4.1] — the
name is not on the unhidable list — and then the call is an ordinary one and this rule
applies again. `std::scaleOf` always reaches the library's.

**Consequence for the reference.** [4] should say that a constant expression is built
from literals, named constants, enumeration names, operators and `scaleOf`, and that it
contains no other calls.

**Implemented in.** `almc0::consts` rejects every call but `scaleOf`, naming the rule
(`consts.rs::scale_of_is_the_one_call_that_folds`). Folding `scaleOf` of a *variable*
needs the type graph, which is built after the constant pass — the dependency runs that
way because array sizes and `fixed` precisions are constants — so the checker supplies
the scale through a hook (`check.rs::scale_of_supplies_a_scale`). The scale itself comes
from `types.rs::Types::scale_of`.

---

## A-005 — Assignment compatibility of a named type

**Where.** [3.5] ("Type compatibility is by name: two types are the same only if they
are the same declared type"), the tag rules of [7.4], `type String is ref array of
char;` [3.4], and the `concat` example of [11].

**The gap.** [3.5], read literally, makes a value assignable to a variable only when
the two types are the same declared type. The reference's own `concat` example then does
not compile:

```
proc concat(a: String, b: String): String
  var r: String;
begin
  r := new(array of char, len(a) + len(b));
```

`r` has the declared type `String`; `new(array of char, n)` has no declared type at all.
The same holds for every string the library builds. Meanwhile [7.4] settles the *number*
case in so many words — "an untagged value, or a value with the same tag, can be
assigned to a variable of the named type ... A tagged value cannot be assigned to a
variable with a different tag" — and says nothing about reference types, because tags
are defined only for `int` and `fixed` (QUESTIONS §6).

So the reference answers the question for numbers, contradicts itself for everything
else, and the two answers are the same answer written for different types.

**Decision.** One rule, for every type. A value may be assigned to a variable when:

1. their underlying types match — what the type is declared *as*, following every
   `type X is Y;` to the end; and
2. if the value's type carries a declared name, it is the variable's declared name.

An unnamed value therefore goes into a variable of a named type, and back out again;
two different declared names never mix, whatever they are declared as.

**Why.** It is [7.4]'s tag rule with the word "number" removed, and it is the only
reading under which the reference's own example compiles while `Dollars` and `Euros`
stay apart. The alternatives both fail on something the reference states: requiring the
same declared type rejects `concat`, and comparing only underlying types makes
`total := fare;` legal, which [11] says is an error.

**What it costs.** `type Handle is ref Node;` and `type Other is ref Node;` do not
interchange, exactly as `Dollars` and `Euros` do not. That is the point of writing two
names rather than one.

**Consequence for the reference.** [3.5] should state this rule once, for all types,
and [7.4] can then introduce tags as its arithmetic half — which is what tags are: the
same name-matching rule applied to operands rather than to assignment.

**Implemented in.** `almc0::check`'s `assign`, over `almc0::types::named_id`. Pinned by
`tests/conformance/check-assignment-and-tags` and by
`check.rs::two_declared_types_with_one_underlying_type_do_not_mix` and
`::an_unnamed_value_goes_into_a_variable_of_a_named_type`.

---

## A-006 — `_` keeps the tag of a named number type

**Where.** [7.4]'s tag rules, and [2], where `_` is negation.

**The gap.** [7.4] gives `+`, `-` and the comparisons the tag rules, and then: "Every
other operation (`*`, `/`, `div`, `mod`, `divide`, `rescale`, `floor` and so on) accepts
any tags and gives an untagged result." `_` is named in neither list. Taken literally,
"every other operation" includes it, and `_price` is untagged.

**Decision.** `_` keeps the tag. `_price` is a `Dollars`.

**Why.** The literal reading silently defeats the check tags exist for. An untagged
value mixes with any tag, so if `_` untagged its operand then

```
fare := _price;        # Euros := negated Dollars
total := price + _fare;
```

would both compile, and a program could launder a tag through a double negation. The
purpose on record is "it catches adding euros to dollars without building a units
system" (`justification.md` §3), and only this reading serves it.

Negation is also the one operation that cannot change what a value *is*: it changes the
sign. `_x` is `0 - x`, and `-` keeps the tag, so the two spellings of one operation
should not disagree.

**What it costs.** A program that wants an untagged negation writes `x * _1`, since `*`
gives an untagged result.

**Consequence for the reference.** [7.4] should name `_` alongside `+` and `-` as an
operation that keeps a tag, and the "every other operation" list should say that it
covers the binary operations and the built-in procedures.

**Implemented in.** `almc0::check`'s `Negate` arm. Pinned by
`check.rs::negation_keeps_the_tag` and by
`tests/conformance/check-assignment-and-tags`.

---

## A-007 — `tap` is a weak reference, which [8.5.4] forbade

**Where.** [8.5] rule 4, against [7.6].

**The conflict.** Rule 4, "No collector hooks", read: "There are no finalizers, no weak
references, and no queries of heap size or collection state." A `tap` is a reference that
does not keep its object alive, which is what a weak reference is. The rule and the new
[7.6] cannot both stand as written.

**The decision.** Rule 4 keeps its purpose and loses that clause. What the rule was
protecting is the *determinism* of the heap, not the absence of non-owning references:
a finalizer runs user code at a time the collector picks, and a heap-size query reports
collector state, so both make timing observable. A tap does neither. Whether a tap is
stale is decided by its owner's release, which [7.6] fixes at a point in the program
text, so the answer is the same in every implementation and every run.

**Why not another name for it.** Calling a tap something other than a weak reference
would be word-play. The honest statement is that the language now has one, that it is
deterministic, and that the three things rule 4 actually excluded — finalizers,
destructors, heap queries — are still excluded.

**What it costs.** A reader who knows rule 4 from the first specification has to be told
it changed. [8.5.4] now says so in its own text.

**Implemented in.** The rewritten [8.5] rule 4, and [7.6]'s tap paragraph. Nothing in
`almc0` yet; the checker work is the Phase 2 tap rules.

---

## A-008 — An instance import between two members breaks their group

**Where.** [4.3] ("A declaration that starts with `also` joins the group of the
declaration just before it") against [4.4] ("an instance import may stand among the
declarations").

**The gap.** [4.3] defines a group as "a declaration that does not start with `also`,
followed by all the `also` declarations after it", and forbids `also` "after any other
kind of declaration". [4.4] then lets an instance import stand among the declarations.
Neither says whether such an import is *transparent* to grouping. So

```
type Tree is record kids: ref Forest; end;
import Inst is Gen(int);
also type Forest is record trees: ref array of ref Tree; end;
```

has two defensible readings: the import is the declaration just before `also`, which
makes this "after any other kind of declaration" and an error; or imports are interlopers
that grouping looks through, which makes it legal.

**Decision.** It is an error. [4.3] says "the declaration just before it", and an instance
import *is* a declaration — it declares a name, which occupies the module's namespace
[4.1]. Reading "declaration" as "declaration of a type or a procedure" would require the
reference to say so.

**Why this direction.** It is the retractable one. Permitting it later breaks no program
that can be written today; forbidding it later would break programs that relied on it.
The cost is one line moved, and the diagnostic says which line.

A plain `import` line is a different matter and does **not** break a group: [10] puts
import lines before the declarations, so one cannot stand between two members.

**Consequence for the reference.** [4.3] should say whether a declaration that is neither
a type nor a procedure — an instance import in particular — may stand inside a group.

**Implemented in.** `almc0::resolve::collect`, which records the instance import's kind
rather than clearing it. Clearing it was the original behaviour and produced the wrong
diagnostic: "`also` must follow another declaration, so it cannot come first", of a
declaration with other declarations above it. Pinned by
`resolve.rs::an_instance_import_between_two_members_breaks_the_group`.

## A-009 — the borrow clauses are one rule, and it is about the target

**Section.** [7.2], Parameters.

**What it says.** "A borrow therefore cannot be the source of a move, cannot be stored in
a field or array element, and cannot be returned; where a reference must outlive the
call, assign it to a `tap` and store or return that."

**The gap.** Three cases are listed, and they do not cover the same ground. "Stored in a
field or array element" names two places by *shape*; "cannot be the source of a move"
names a relation; "cannot be returned" names a statement. A local of `ref` type is in
none of the three lists by name, yet `mine := c` with `mine` an owning local is exactly
the escape the first clause exists to stop. Read strictly by shape, storing a borrow in
an owning local would be legal and storing it in a field would not, which is a
distinction nothing in the section supports.

**Decision.** The three clauses state one rule: **a borrow may not reach an owning
place.** A field or an element of `ref` type owns, which is why those two are named; a
local of `ref` type owns no less. A `tap` target is always allowed, which is the escape
the same sentence offers, so the test is on the kind of the *target* and never on the
shape of the target expression. Returning is the case where the owning place is the
caller's.

**Why this direction.** The sentence gives its own reason — "a borrow reaches the
caller's object for the duration of the call without owning it" — and that reason does
not distinguish a field from a local. Any other reading makes the rule an enumeration of
syntax rather than a consequence of ownership, and leaves a hole that the simplest
possible program falls into.

**What is *not* restricted.** Passing a borrow on as an argument to another `ref`
parameter, since [7.2] says "passing an argument to it never moves". And anything reached
*through* a borrow: `c.next` is the caller's own owning field, so moving out of it is an
ordinary move, not an escaping borrow.

**Consequence for the reference.** [7.2] should state the rule once, in terms of owning
places, and give the three cases as examples rather than as the rule.

**Implemented in.** `almc0::check::borrow_does_not_escape`, called from the assignment and
`return` statements. Pinned by `check.rs::a_borrow_cannot_be_stored_in_a_field_or_an_element`,
`::a_borrow_cannot_be_returned`, `::a_borrow_cannot_be_the_source_of_a_move`, and — for
the half that must stay legal — `::a_borrow_may_become_a_tap_and_the_tap_may_escape` and
`::a_borrow_may_be_passed_on_and_what_it_reaches_may_be_moved`.

## A-010 — the parameter position is non-owning in both directions

**Sections.** [7.2], Parameters; [7.6], Memory; [8.4], the step table.

**What it said.** [7.2]: "A parameter is an alias for the caller's variable, so assigning
to a parameter changes the caller's variable", and the compiler's reading of it, "a
variable argument is an alias for the caller's variable, so its type must match exactly".
[7.6]: "a `tap` does not own its object, so it cannot become an owner."

**The gap.** Those two together refuse a `tap R` argument for a `ref R` parameter, while a
`ref R` argument for a `tap R` parameter is accepted — the reference's own search example
does it. The asymmetry has no basis. Both directions are non-owning at the parameter
position, because [7.2] says in the same paragraph that **a parameter does not own**. The
refusal is [7.6]'s, and [7.6] is about owners.

This is the third time the same mistake appears: A-009 was `ref` read as owning on the way
*out* of a procedure, [7.2]'s result clause is the same thing through the result, and this
is it on the way *in*.

It was not a theoretical gap. Together with A-009 it made the reference's own example in
[11] "Hiding a library name" — a procedure returning one of its two `String` arguments —
impossible to write at all: the result had to become a `tap`, and then no procedure in
`std` would accept it, because every one of them takes `String`.

**Decision.** A reference and its tap form may be given to each other's parameter, in
either direction. `ref R` to a `tap R` parameter takes a tap; `tap R` to a `ref R`
parameter takes a **borrow**, checked once at the call and raising `StaleTap`. Both are
conversions, so the argument is evaluated into a temporary and the temporary is what the
callee aliases; the temporary does not own, so nothing is released when it goes out of
scope.

**The consequence [7.2] has to admit.** "A variable argument is an alias for the caller's
variable" is now explicitly not true of a converted argument, so assigning to such a
parameter does not reach the caller's variable. This is not a new exception — it was
already untrue for the `ref`-to-`tap` direction the reference itself uses — but it was
never stated. [7.2] now says which arguments alias and which convert.

**Why the parameter stays a borrow rather than a tap.** The obvious alternative was to
make read-only parameters `tap` throughout the library and change nothing in the language.
It is the wrong trade, and for a reason that is about cost rather than taste: a `tap`
parameter *can* go stale mid-call, because [7.2] permits aliasing — `f(o: ref Cell, t: tap
Cell)` given the owner and a tap to it can release through `o` and leave `t` stale. So a
`tap` parameter must be checked at every dereference, which [8.4] charges a step for, and
read-only work on a borrowed string would cost a step per character. Checking once at the
call and borrowing thereafter is sound, is one step, and leaves `std`'s signatures alone.

**New in [8.4].** "Converting a `tap` argument to a `ref` parameter, which checks it once
| 1". One step, at the call, in place of one per dereference inside it.

**Implemented in.** `almc0::check::argument`, which now admits both directions;
`almc0::lower`, which emits `taken` or the new `borrow` instruction into a *borrowing*
temporary; and `alm_core::ir::Slot::borrows`, the third state the slot map needed — a slot
that holds a reference and owns nothing while being no procedure's parameter. Without it a
converted argument had to be mislabelled: as a parameter it breaks the frame layout, as an
owner it makes the release walk free the caller's object. Pinned by
`ir::verify::tests::a_parameter_marked_as_owning_is_rejected` and by
`tests/lowering.rs`, which lowers both examples of [11] and `guide.md` §10.

## A-011 — an owning temporary is released at the end of its statement

**Where.** [7.6], "Release"; [8.5.1], live size.

**What the reference says.** "An object is released when its owner is overwritten, when
an owning local goes out of scope or its frame is unwound (8.4), or when the object that
owns it is released." Four release points, and a temporary is none of them: the reference
never says where a call's result is held. [6] comes closest — "a record or fixed-length
array result is read from the temporary that holds it", and "as an argument it is a
temporary (7.2)" — but it says nothing about a temporary's lifetime, and until now
nothing had to, because before ownership the collector answered the question.

**Why it needs an answer.** `proc get(): ref Node` returns an owner. `n := get().key`
puts that owner somewhere, and whatever holds it owns a live object. Two readings are
available and they differ observably:

- The temporary is an unnamed local, released when the frame is unwound. Then a
  procedure with four such call sites pins up to four objects for its whole duration, and
  a task's live size depends on **how many call sites a procedure happens to contain** —
  a fact about the program's shape that no rule in [7.6] mentions. [8.5.1] makes live
  size observable through `OutOfMemory`, so this is not a question of tidiness.
- The temporary's scope is the statement, so it is released at the end of the statement
  whose expression created it. Live size is then a property of what the text does, which
  is what [12] settled when it listed "release at points the program text names".

**The ruling.** The second. An owning temporary is released at the end of the statement
that created it, innermost first, and a condition's temporaries are released where the
condition is consumed rather than at the end of the `if` or `while` — otherwise a loop
body holds the condition's object for every iteration it runs.

**What it costs.** Nothing in the common case: a temporary whose value was moved into a
variable holds `nil` by the release, and releasing `nil` frees nothing and charges
nothing. What it buys is that `while c do n := get().key; end;` holds one object at a
time rather than one per iteration of the surrounding procedure's lifetime.

**One change to the IR this forced.** `release p` now leaves `p` `nil`, so that release
is idempotent (`ir.md` §3.2). A short-circuit `and` leaves one branch's temporary
unwritten, so the release at the end of the statement reaches a place that an earlier
pass through the same block filled; without the emptying that is a double free, and
ruling it out would need lowering to prove which paths wrote which temporary.

**Implemented in.** `almc0::lower::{temp, temps_mark, release_temps}`, with the scope
opened per leaf statement in `lower::stmt`, inside `condition`, and inside `return_stmt`
after the result slot is allocated — the result must outlive the release of the
expression that produced it.

## A-012 — a reference names a record or a fixed-length array

**Where.** [3.2], "References never point to `int`, `bool`, `char`, `byte` or `fixed`
values", read beside `ir.md` §8.1, "a reference names a record or an array, never another
reference".

**The gap.** [3.2] names the five scalar types and stops. It does not say that a `ref` or
a `tap` may not name *another reference*, and it does not say what happens with the other
one-unit types either — a `mailbox`, a `task`, a `view`, a `File`.

The grammar hides the gap, which is why it survived into Phase 3: `type = ... | "ref"
ident | "tap" ident`, so `ref int` is a syntax error and there is nothing to check. But a
*name* reaches anything:

```
type N is int;                  # `ref N` is a reference to an `int`
type Buf is ref array of int;   # `tap Buf` is a reference to a reference
```

Both compiled. Neither can ever hold anything: `new` takes a record or an `array of T`, so
no expression in the language yields a value of either type, and the only inhabitant is
`nil`.

**Why it is not merely useless.** §8.1's rule is what the acyclicity argument rests on —
"a `ref` costs one unit and never reaches its referent's layout", which is what lets a
record hold itself by reference while holding itself by value is refused. `Ref(RefArray)`
is a reference whose referent is a reference, and the IR verifier accepted it: the match
in `referents()` had an arm for `RefArray`/`TapArray` beside the record-and-array arm, so
the one rule the function exists to enforce could be violated without a fault. A crafted
artifact could therefore carry a reference chain the type rules say is impossible.

**The ruling.** A `ref` or a `tap` names a record or a fixed-length array. Anything else
— a scalar, another reference, a `mailbox`, a `task`, a `view`, an opaque type — is a
compile error where the type is written. A type parameter is accepted inside a generic
module, since it is opaque there [4.4] and the instance is checked separately.

**What it costs.** Nothing that could be written usefully. Nothing in the corpus, the
documents or `lib/` changed.

**Implemented in.** `almc0::check::type_rules`, which every written type passes through —
a `type` declaration, a `share`, a parameter, a result and a `var`. The verifier's
`referents()` lost the arm that let the same shape through.

## A-013 — The source of a move is emptied before the target is released

**The rule as written.** [7.6]: "Assigning an owning `ref` to another owning `ref` moves
the object, and the source becomes `nil`. If the target is not `nil`, the object it held is
released first, before the move."

**What the two sentences together say.** Read in order, the target's release comes first
and the source is emptied as part of the move that follows. That order is wrong for the
commonest statement there is in a language whose structures are owned chains:

```
s.top := s.top.link;
```

Releasing `s.top` first frees the cell the source is a field of — and, depth first, the
whole rest of the list, since `link` owns the next cell. The move then reads freed storage
and stores whatever is there. The reference's own generic-stack example in [4.4] is exactly
this statement, so the rule as written contradicts the document's own worked example rather
than some exotic program.

**The ruling.** An owner-to-owner assignment happens in this order:

1. the source's value is taken and the source becomes `nil`;
2. the target's object, if any, is released, depth first in field and index order;
3. the taken value is stored in the target.

[7.6]'s sentence stands as written with respect to what a reader asks of it — the old
object is released before the new value is in the target, and the source is still emptied —
and the only thing fixed is where the emptying sits. Every step the reference requires still
happens, and the invariant it exists to protect holds throughout: between (1) and (3) the
object has no owner and exactly one name, which is the value being carried.

**Why the invariant is not weakened.** Emptying first can never free something the old order
would have kept: the source held an object, and a place that holds `nil` owns nothing, so
step 2 releases a strict subset of what it released before — strictly less, by exactly the
object being moved and what it owns, which is precisely the object the statement keeps.

**What it costs.** A frame slot, in the only shape that needs one. The source is taken into
an owning temporary before the release, and a temporary is needed only where the source can
lie inside the released graph — a field or an element. A frame slot cannot: no heap object
owns a frame, so `s.top := c` and `t.entries := bigger` lower exactly as they did and no
golden snapshot of them changed. The temporary holds `nil` by the end of the statement,
having been moved out of, so A-011's release of it frees nothing.

**Implemented in.** `almc0::lower::store_scaled`, which is every assignment. `ir.md` §3.2
states the order the two instructions are emitted in.

## A-014 — "A byte costs one step" is every byte that crosses the boundary

[9.3] ends with two sentences: "A byte costs one step. Eight bytes of an array cost one
size unit (8.4)." The second is plainly about the `byte` type, and [8.4]'s table says
exactly that. The first cannot be about the type: the same table prices "`int` and `byte`
arithmetic, comparison, indexing" as **free**, so a byte in an expression already costs
nothing and the sentence would contradict the row four lines above it.

**What it means here.** Every byte an operation of [9.3] moves across the boundary costs
one step, read or written, in addition to the one step [8.4] charges the statement. Text
operations pay it on the bytes of their UTF-8, not on the code points of the string.

**Why text and not only `readBytes` and `writeBytes`.** The narrow reading — that the
sentence governs only the two operations with `byte` in their names — leaves `writeLine`
of a megabyte costing one step while `writeBytes` of the same megabyte costs a million.
That is not a cost model; it is a hole in one. [8.4] states the principle the table is
built on: "Expressions are otherwise free because their size is fixed by the program text,
and anything that loops is charged." Encoding a string loops over its characters, and the
length is not fixed by the program text. A budget that does not see it does not bound the
program, which is what the budget is for.

[9.3] also puts text and byte operations on the same footing in the sentence before:
"Text operations and byte operations on the same file may be mixed. Text operations decode
and encode UTF-8 and byte operations do not." The only stated difference between them is
the encoding, so a cost that applied to one and not the other would need a reason the
section does not give.

**Why after the transfer and not before.** [8.4]: "An operation cannot be interrupted: if
it costs more than the budget left, it completes and the balance goes negative." So the
bytes are already buffered or already read when the charge is made, and under
`--strict-steps` the `OutOfSteps` it raises is raised against an operation that happened.

**What it costs.** Two conformance cases were retuned, because their budgets were set
against the table without this row: `run-strict-steps` completes six iterations where it
completed seven, and `run-unwind-once` needs 28 steps where 20 did. Both still measure
what they were written to measure; the numbers are the step table applied to one program,
and the table gained a row.

**Implemented in.** `almrt::file::charge_bytes`, which every read and write of [9.3] goes
through.
