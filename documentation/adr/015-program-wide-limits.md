# ADR-015: Program-wide limits on tasks and memory

Status: accepted.

## Context

[8.9] listed eleven options. Nine were **per task** — `--steps`, `--memory`, `--depth`,
`--handles`, `--grace`, `--grace-time`, `--socket-buffer` and the two `--init-*` — and two
were global, `--shared-memory` and `--seed`. Nothing capped the number of tasks, and
[8.1] guarantees a task cannot outlive its parent, so the tree only grows.

`justification.md` therefore claimed a bound over an unbounded index set: "Real memory is
bounded by the sum of the task limits." Every per-task limit was vacuous as a statement
about the program:

- **Memory.** Units undercount real bytes by 4× to 8×, so 16 Mi units is roughly 64–128 MB
  per task, and about twenty tasks exhaust a 2 GB container.
- **Steps.** The budget is per task *per round* and refreshes every round, so N tasks give
  the program N × 1,000,000 steps a round, for ever. `--steps` bounded no computation.
- **Handles.** 1024 open files *per task*, against an OS limit of a few thousand for the
  process. Twenty tasks can exceed what the kernel will give, and the program gets an
  `IOError` from a limit the language never named.

A spawn loop costs the parent about one step plus the copy price per spawn, so it runs
10^5–10^6 spawns a round indefinitely. Under ADR-009 each task is an OS thread, so what
fails first is the thread count and the address space, and no Alúma exception is raised
at all.

## Decision

Two new options in [8.9]: `--tasks` (default 4096) caps live tasks, and `--total-memory`
(default 1 Gi units) caps the sum of their live sizes. Both are checked at the boundary
that numbers the round's new tasks, in the order [8.1] already fixes — creator's number,
then creation order. A task that would exceed either limit is numbered and then fails at
once with `OutOfMemory`, which its parent observes through [8.6]'s existing path.

## Reasons

- **No new machinery.** [8.1] already defines a deterministic total order over a round's
  new tasks, evaluated at a barrier where no two tasks race; [8.6] already routes a
  child's failure to its parent at `sync`, `await` and `awaitChange`; [8.5.1]'s count is
  already maintained per task, so summing it at a barrier is addition. All three existed.
- **The barrier is where determinism is free.** Checking inside a round would mean two
  tasks racing for the last slot. At the boundary the order is already specified, so the
  outcome cannot depend on which task ran first or on the number of processors [8.7.2].
- **A global limit is not foreign to the design.** `--shared-memory` is already
  program-wide. Tasks were the one resource that multiplies all the others and was left
  uncapped; this is an omission, not a position.
- **Failing the newest preserves the root.** Over `--total-memory`, tasks are failed in
  descending number order, so the initial task and its early structure survive and the
  program can report rather than die.

## Consequences

- Both values are part of the program's identity [8.9], so they enter the identity hash
  and a replay must use the same ones.
- `alm-core`'s options record gains two fields. Nothing in Phases 0–2 is affected; the
  check itself is Phase 6 runtime work.
- A program that legitimately wants many tasks must raise `--tasks`. That is the point:
  the number becomes a stated part of the program rather than whatever the kernel allows.
