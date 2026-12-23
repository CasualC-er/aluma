# `std`

The parts of the standard library written **in Alúma** rather than built into the
runtime: the string procedures of [9.4] — `concat`, `stringcmp`, `stringEqual`,
`substring`, `find`, `startsWith`, `endsWith`, `join`, `split`, `repeat`, `padLeft`,
`padRight`, `trim`.

Everything here is compiled by the same compiler as a user program, which is the point:
it exercises the language early and keeps the host-language surface small (plan Phase 4).

## How it is found

`std.alm` is this module. The compiler is told where it lives with `almc0 --std <dir>`,
which is **not** `--path`: `--path` defaults to the main module's directory [8.9], so a
program that happened to sit beside a `std.alm` would otherwise replace the standard
library, and [4.1] says `std` "cannot be declared". `Net` may be replaced by a file on
the path; `std` may not.

There is no default, for the same reason `almbe --runtime` has none: a guessed path turns
a missing library into a puzzling error somewhere downstream instead of a sentence. With
no `--std`, only the runtime-supplied part of `std` exists (abi §12).

`std` is loaded before every other module, whether or not it has a source file: [4.1]
imports it into every module automatically, so [4.2]'s "in declaration order, imports
first" puts it first, and ADR-008 requires the IR's module order to be exactly that
traversal.

## What is not here

The rest of `std` is in the runtime, because it has to reach a file descriptor, parse, or
draw a random number — `writeLine`, `strInt`, `readLine`, `args`, the bit and wrap
operations (abi §12). The polymorphic built-ins of [9] and [9.5] are checked and lowered
by the compiler itself and have no source anywhere.

`std` has no list, map or set: they are deferred [12.1], and `lib/support/` is where
`almc`'s own collections go (plan D11).

## Tests

`tests/conformance/std-tests/stdTest.alm`, per style guide §14: a main module that
checks with `assert` and returns 0. It lives in the corpus rather than here so that the
conformance gates run it like any other case.

`tests/conformance/std` is the snapshot of this module's IR: `std` is in every program's
artifact, so every other golden snapshot elides it and that one keeps it.
