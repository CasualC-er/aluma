# ADR-016: A syscall floor, not a Rust runtime

Status: accepted.

## Context

ADR-002 put the runtime in Rust permanently. With a collector that was unavoidable: a
collector must see frames, slot maps and addresses, and [8.5.3] forbids the language to
reveal any of them. ADR-004 removes the collector, which changes what is actually
foreign.

`justification.md` §1 lists systems programming as a non-goal, so this ADR is not a move
toward one. It is the observation that once release is compiler-emitted, what is left
below Alúma is a short list of system calls and nothing else.

## Decision

The foreign part of the implementation is a **syscall floor**: `mmap`, `munmap`, `read`,
`write`, `open`, `close`, `clone`, `futex`, `clock_gettime` and `exit` — under twenty
entry points, assembly stubs with no logic in them. Everything above the floor is Alúma:
the allocator, the round barrier, the scheduler's bookkeeping, the decimal arithmetic,
the string and array primitives, and `almbe`.

Rust stays until the Alúma replacements exist, component by component, with the Rust
version kept as the differential oracle for each one (ADR-013).

## Reasons

- **The collector was the blocker and it is gone.** Release is code the compiler emits at
  scope exit and on unwind paths (ADR-004, ADR-006), not a runtime service.
- **"Self-hosted" has to mean something checkable.** No language is self-hosted below a
  syscall boundary; Rust is not. Naming the floor makes the claim verifiable instead of
  aspirational, and it is a short enough list to audit.
- **`byte` makes the layer writable.** An allocator over `ref array of int` packing eight
  bytes an element is not a design worth defending. [7.3]'s `byte` and `ref array of byte`
  are what let the floor's buffers be ordinary Alúma values.
- **The floor is not Alúma, so the non-goal holds.** Hardware access stays outside the
  language. What ADR-004 bought is control over *memory*, which is not the same thing.

## Consequences

- Phase 6 and Phase 12 both grow: the floor has to be written and the runtime ported.
  Neither blocks self-hosting of the compiler, which needs only text in and text out.
- The floor is x86-64 Linux only, as ADR-001 already assumed. A second target means a
  second floor, which is the smallest possible porting surface.
- `almrt` in Rust does not disappear on a date; it is retired piece by piece, and each
  piece's retirement is gated on the differential suite agreeing.
