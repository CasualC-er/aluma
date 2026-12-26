//! Lower every program in the corpus that compiles, and verify what comes out.
//!
//! The point is coverage that grows by itself. With no interpreter for an oracle
//! (ADR-013), the verifier is what turns a lowering bug into a rejected artifact instead
//! of a wrong answer, and this is what points the verifier at real programs rather than
//! at hand-built fixtures.
//!
//! A program lowering reports as not yet lowered is **pending**, not a failure: the rest
//! of Phase 3 is still arriving, and a test that failed on every unimplemented construct
//! would have to be disabled, which is the one state a gate must never be in. What is a
//! failure is lowering that *claims* to have succeeded and produces an IR the verifier
//! rejects, or that fails with no diagnostic at all.

use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

/// Every corpus directory holding a manifest that expects the program to compile.
fn compiling_cases(root: &Path) -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    let mut stack = vec![root.join("tests")];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            }
        }
        let manifest = dir.join("test.manifest");
        let Ok(text) = std::fs::read_to_string(&manifest) else {
            continue;
        };
        let mode = field(&text, "mode");
        let Some(main) = field(&text, "main") else {
            continue;
        };
        // A compile-error case is excluded on purpose: it never reaches lowering, so
        // including it would measure the checker and call it lowering coverage.
        if matches!(mode.as_deref(), Some("compile-ok") | Some("run")) {
            out.push((dir.clone(), main));
        }
    }
    out.sort();
    out
}

fn field(text: &str, name: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == name).then(|| v.trim().to_owned())
    })
}

#[test]
fn every_program_that_compiles_lowers_to_a_valid_ir() {
    let root = repo_root();
    let compiler = PathBuf::from(env!("CARGO_BIN_EXE_almc0"));
    assert!(compiler.exists(), "{} was not built", compiler.display());

    let cases = compiling_cases(&root);
    assert!(!cases.is_empty(), "no compiling cases found");

    let mut lowered = 0;
    let mut pending: Vec<String> = Vec::new();
    let mut failures: Vec<String> = Vec::new();

    for (dir, main) in &cases {
        let out = Command::new(&compiler)
            .arg("--emit-ir")
            .arg("--std")
            .arg(root.join("lib/std"))
            .arg("--path")
            .arg(dir)
            .arg(dir.join(main))
            .output()
            .expect("the compiler runs");
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let name = dir.strip_prefix(&root).unwrap_or(dir).display().to_string();

        if stderr.contains("is not valid:") {
            failures.push(format!(
                "{name}: the IR it produced does not verify\n{stderr}"
            ));
        } else if stderr.contains("does not lower") {
            pending.push(name);
        } else if stderr.contains("could not lower this") {
            failures.push(format!("{name}: lowering gave up\n{stderr}"));
        } else if !out.status.success() {
            failures.push(format!(
                "{name}: exited {:?} with no explanation\n{stderr}",
                out.status.code()
            ));
        } else if stdout.trim().is_empty() {
            // The state this test exists to make impossible: no artifact, no complaint.
            failures.push(format!("{name}: produced no IR and said nothing"));
        } else {
            lowered += 1;
        }
    }

    println!(
        "lowering: {lowered} lowered, {} pending, {} failed, of {}",
        pending.len(),
        failures.len(),
        cases.len()
    );
    for p in &pending {
        println!("  pending: {p}");
    }
    assert!(
        failures.is_empty(),
        "{} of {} cases failed:\n\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n\n")
    );
    assert!(lowered > 0, "nothing lowered at all");
}

/// Read the IR of one corpus case, as text.
fn emit(root: &Path, case: &str, main: &str) -> String {
    let compiler = PathBuf::from(env!("CARGO_BIN_EXE_almc0"));
    let dir = root.join("tests/conformance").join(case);
    let out = Command::new(&compiler)
        .arg("--emit-ir")
        .arg("--std")
        .arg(root.join("lib/std"))
        .arg("--path")
        .arg(&dir)
        .arg(dir.join(main))
        .output()
        .expect("the compiler runs");
    assert!(
        out.status.success(),
        "{case} did not compile:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The shapes `try`, `defer` and `raise` lower to.
///
/// A snapshot of the whole file would fail on every unrelated change to lowering, so
/// this pins the decisions instead: what the region table says, where a handler sits
/// relative to the region it belongs to, how a deferred call binds its argument, and —
/// the one that was a bug — that the frame's owners are *not* released before `ret`.
#[test]
fn try_defer_and_raise_lower_to_the_shapes_the_spec_fixes() {
    let root = repo_root();
    let ir = emit(&root, "lower-exceptions", "Unwind.alm");
    let start = ir
        .split("proc Unwind::start")
        .nth(1)
        .expect("start is in the IR");
    let has = |needle: &str| {
        assert!(
            start.contains(needle),
            "expected `{needle}` in:\n{start}\n(full IR:\n{ir})"
        );
    };

    // The handler table is by name, not by position, and the nameless handler is the
    // catch-all [5]. Both arms of one `catch` share a target, and a predefined exception
    // is spelled with an empty module.
    has("catch Unwind::Empty,::DivideByZero -> L2");
    has("catch * -> L3");
    // The nested `try` is a region of its own, opened and left inside the outer one.
    has("region 1\n      catch ::Overflow -> L5");
    has("tryenter 0");
    has("tryenter 1");
    has("tryleave 1");

    // A handler runs *outside* the region it belongs to, so it neither re-enters it nor
    // leaves it: the branch out of region 1's handler reaches the block that leaves
    // region 0, and region 0's own handlers leave nothing.
    let handler = start.split("L5:").nth(1).expect("region 1's handler");
    let handler = handler.split("L4:").next().unwrap();
    assert!(
        !handler.contains("tryleave") && !handler.contains("tryenter"),
        "a handler must not enter or leave its own region:\n{handler}"
    );

    // One record per `defer` statement, bound to the *place* of a variable argument so
    // the call reads it when it runs [5.1].
    has("defers=1");
    has("deferrec 0 Unwind::cleanup(s0)");

    // A bare `raise` in a handler re-raises [5]; a named one carries its module.
    has("reraise");
    assert!(
        ir.contains("raise Unwind::Empty"),
        "a module exception keeps its module:\n{ir}"
    );

    // The bug this file was written for. [5.1] fixes the order at a return — result,
    // then the deferred calls, then the frame — and "objects the recorded call refers to
    // stay reachable until it has run". Lowering releasing the frame's owners before
    // `ret` would hand `cleanup` a `nil` it was recorded with a live object for, so `ret`
    // owns frame release and lowering emits none of it (`ir.md` §3.5).
    let exit = start.rsplit("L1:").next().expect("the exit block");
    assert_eq!(
        exit.trim(),
        "ret",
        "the exit block must be `ret` alone, with no release before it:\n{exit}"
    );
    // `owner` is an owning slot, so there *is* something to release — the assertion
    // above would pass vacuously otherwise.
    has("owns");
}

/// `byte` narrowing, and selectors on a call's result.
///
/// Three decisions, each of which would be invisible in a passing compile: that a value
/// on its way into a `byte` is computed as an `int` and checked once at the write [7.3],
/// that a widening copy is *not* checked, and that an owning call result is released at
/// the end of its statement rather than at frame exit (A-011).
#[test]
fn byte_narrowing_is_checked_and_a_call_result_takes_selectors() {
    let root = repo_root();
    let ir = emit(&root, "lower-byte-and-selectors", "Narrow.alm");
    let start = ir
        .split("proc Narrow::start")
        .nth(1)
        .expect("start is in the IR");

    // `b := b + 1`: the add is an `int` add into an `int` temporary, checked, then
    // narrowed. [7.3] carries byte arithmetic out "on `int` values" and never wraps, so
    // computing in a byte-width temporary would wrap before anything could object.
    let add = start
        .split("iadd s5")
        .nth(1)
        .expect("the add")
        .lines()
        .take(3)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        add.contains("bytecheck s5") && add.contains("copy s0 s5"),
        "the narrowing copy must be guarded by a check on its source:\n{add}"
    );

    // Every `bytecheck` guards the copy on the very next line, and names that copy's
    // source — not its destination, and not some other place. Checking the destination
    // would prove nothing, since the destination is where the wrapped value would
    // already be.
    let lines: Vec<&str> = start.lines().map(str::trim).collect();
    let mut checks = 0;
    for (i, line) in lines.iter().enumerate() {
        let Some(checked) = line.strip_prefix("bytecheck ") else {
            continue;
        };
        let checked = checked.split(' ').next().expect("the place checked");
        let next = lines.get(i + 1).copied().unwrap_or("");
        let src = next
            .strip_prefix("copy ")
            .and_then(|r| r.split_once(' '))
            .map(|(_, src)| src);
        assert_eq!(
            src,
            Some(checked),
            "a `bytecheck` must be followed by the copy of the value it checked, at \
             line {i}:\n{start}"
        );
        checks += 1;
    }
    // `b := 7`, `b := b + 1` and `buf[1] := n` narrow; the four widening writes do not.
    assert_eq!(
        checks, 3,
        "three narrowing writes in this program:\n{start}"
    );

    // A widening copy is free of it: a `byte` place cannot hold a value out of range, so
    // `n := b` and `n := valued().age` need nothing. This is the half a verifier that
    // demanded the check unconditionally would get wrong.
    assert!(
        start.contains("charge 1 stmt\n      copy s1 s0\n"),
        "`n := b` must be a bare copy:\n{start}"
    );

    // [6]: the selectors apply to the result; a reference result is followed, a record
    // result is read from the temporary that holds it. Both are `field` — `owned()`
    // returns `ref Point` and `valued()` returns `Point` — which is why one instruction
    // serves both.
    assert!(start.contains("s11 = call Narrow::owned()"), "{start}");
    assert!(start.contains("p2 = field s11 0 ref"), "{start}");
    assert!(start.contains("s12 = call Narrow::valued()"), "{start}");
    assert!(start.contains("p3 = field s12 0 ref"), "{start}");

    // A-011: the owning result is released at the end of its statement. The by-value
    // result owns nothing, so it is not released at all — the check that this is about
    // ownership and not about being a temporary.
    let owned = start
        .split("p2 = field s11 0 ref")
        .nth(1)
        .expect("the field");
    assert!(
        owned.contains("release s11"),
        "an owning call result is released at the end of its statement:\n{owned}"
    );
    assert!(
        !start.contains("release s12"),
        "a result that owns nothing is not released:\n{start}"
    );
}

/// The rounding rules of [7.4].
///
/// Four decisions that a compiling program would not reveal: where the scale of a
/// quotient comes from, when single rounding suppresses the assignment's own rescale,
/// that an intermediate carries its own scale rather than the destination's, and that a
/// literal does too.
#[test]
fn rounding_steps_round_where_seven_four_says() {
    let root = repo_root();
    let ir = emit(&root, "lower-rounding", "Round.alm");
    let start = ir
        .split("proc Round::start")
        .nth(1)
        .expect("start is in the IR");
    let body: Vec<&str> = start.lines().map(str::trim).collect();
    let after = |needle: &str, n: usize| -> Vec<String> {
        let at = body
            .iter()
            .position(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("`{needle}` is not in:\n{start}"));
        body[at..(at + n).min(body.len())]
            .iter()
            .map(|s| (*s).to_owned())
            .collect()
    };

    // "Division `/` gives the quotient at the sum of the two scales": 2 + 2 = 4, and the
    // destination is scale 4, so nothing is rescaled afterwards.
    //
    // What follows is the store, not a `copy`: a `fixed` slot owns its limbs (abi §11.1),
    // so overwriting one releases the old decimal first and then moves (A-013). It was a
    // `copy` while a `fixed` slot did not own -- which is to say that assigning to a
    // `fixed` variable leaked its previous value.
    let exact = after("ddiv s6", 6);
    assert!(exact[0].contains("scale=4"), "{exact:?}");
    assert!(
        !exact[0].contains("rounded"),
        "an exact division is not rounded: {exact:?}"
    );
    assert!(
        !exact.iter().any(|l| l.starts_with("rescale")),
        "an exact division needs no rescale after it: {exact:?}"
    );
    assert!(
        exact.iter().any(|l| l.starts_with("release s2"))
            && exact.iter().any(|l| l.starts_with("move s2")),
        "the old decimal is released before the new one lands (A-013): {exact:?}"
    );

    // Single rounding, the whole point of the rule: one division, rounded once "to the
    // smaller of its own scale and the destination's scale, so the assignment loses
    // nothing more". Scale 2, not 4, and no rescale follows — a second rescale here
    // would be the second rounding the rule exists to prevent.
    let single = after("ddiv s7", 6);
    assert!(
        single[0].contains("scale=2") && single[0].contains("rounded"),
        "{single:?}"
    );
    assert!(
        !single.iter().any(|l| l.starts_with("rescale")),
        "single rounding emits no rescale: {single:?}"
    );

    // And when the destination is as wide as the quotient, the smaller of the two is the
    // quotient's own scale, so the same rule leaves it at 4.
    assert!(after("ddiv s8", 1)[0].contains("scale=4"));

    // Not a single step: the division rounds at its own scale and the assignment rounds
    // again. [7.4] says that "can differ from rounding once", which is why the compiler
    // warns rather than quietly folding them.
    let twice = after("ddiv s9", 6);
    assert!(twice[0].contains("scale=4"), "{twice:?}");
    assert!(
        twice.iter().any(|l| l.starts_with("dadd")),
        "the add is between the two roundings: {twice:?}"
    );
    assert!(
        twice
            .iter()
            .any(|l| l.contains("rescale") && l.contains("scale=2") && l.contains("rounded")),
        "the assignment rounds again, at the destination's scale: {twice:?}"
    );

    // "The same rule applies when a `fixed` is assigned to an `int`" [7.4]: a rescale to
    // scale 0, which is the rounding step that loses the fractional digits, and then the
    // conversion from a decimal object to a word -- two instructions, because the two
    // things they can raise are different. `LostPrecision` belongs to the rescale and
    // `Overflow` to the conversion, and an `int` holding what a `fixed(30, 0)` held is
    // `Overflow` with nothing lost.
    let across = body
        .iter()
        .position(|l| l.contains("rescale") && l.contains("scale=0") && l.contains("rounded"))
        .unwrap_or_else(|| panic!("a `fixed` into an `int` rescales to 0:\n{start}"));
    assert!(
        body[across..(across + 3).min(body.len())]
            .iter()
            .any(|l| l.starts_with("toint")),
        "and then converts: {:?}",
        &body[across..(across + 3).min(body.len())]
    );

    // "Addition and subtraction are exact, with the larger of the two scales": both
    // operands are scale 2 here, so the result is, and nothing is rescaled.
    let add = after("dadd s14", 6);
    assert!(
        !add.iter().any(|l| l.starts_with("rescale")),
        "an exact add needs no rescale: {add:?}"
    );

    // A literal keeps its own scale. `1v005` into a `fixed(7,2)` has a third fractional
    // digit, and the assignment is where it is checked — typed at the destination's
    // scale it would vanish with neither a `LostPrecision` nor a rounding.
    assert!(
        body.iter()
            .any(|l| l.contains("rescale") && l.contains("scale=2") && l.contains("rounded")),
        "the literal is rescaled at the assignment:\n{start}"
    );
    // `1v0` widens to scale 2 and loses nothing, so its rescale is not a rounding one.
    assert!(
        body.iter()
            .any(|l| l.contains("rescale") && l.contains("scale=2") && l.contains("exact")),
        "a widening rescale is exact:\n{start}"
    );
}

/// A `share` is read by index, and a constant never reaches a place at all.
///
/// Both are [4.2]'s and [4.1]'s, and both are decisions a second compiler has to repeat
/// exactly: the index is the share's position in its module's declaration order, which
/// is the order the shares are built in, and nothing else in the artifact records it.
#[test]
fn a_share_is_read_by_its_index_and_a_constant_is_folded() {
    let root = repo_root();
    let ir = emit(&root, "lower-shares", "Reader.alm");
    let start = ir
        .split("proc Reader::start")
        .nth(1)
        .expect("start is in the IR");

    // `First` is declared before `Second`, so it is index 0 and `Second` is index 1.
    // A compiler that interned the names instead would still verify and still round
    // trip; it would simply read the wrong shared value.
    assert!(
        start.contains("shared Tables 0"),
        "`Tables::First` is the first share declared, so it is index 0:\n{start}"
    );
    assert!(
        start.contains("shared Tables 1"),
        "`Tables::Second` is the second, so it is index 1:\n{start}"
    );

    // A constant is a value, not a place [4.1], so no `shared` and no `field` for it:
    // `Tables::Size` is a `load` of a constant, and the constant table holds 8.
    assert!(
        ir.contains("int 8"),
        "`Tables::Size` is folded into the constant table:\n{ir}"
    );
    assert!(
        ir.contains("fixed 125 scale 2"),
        "`Tables::Rate` is folded with its own scale, not the destination's:\n{ir}"
    );

    // The module's own share, read without qualification, is the same instruction. The
    // bare name reaches it only because no slot has it, which is the scope order of
    // [4.1]: a local hides a share, a share does not hide a local.
    let own = ir
        .split("proc Tables::own")
        .nth(1)
        .expect("own is in the IR");
    assert!(
        own.contains("shared Tables 1"),
        "`Second` inside `Tables` is the same share as `Tables::Second`:\n{own}"
    );
}

/// An allocation is charged the copy price of what it creates, folded where the text
/// fixes the length [8.4].
///
/// The totals here are the ones the table gives, and they are not interchangeable with
/// a dynamic charge of the same value: a folded charge and a `chargedyn` are different
/// bytes, so the fixpoint comparison would see a second compiler that declined to fold.
#[test]
fn an_allocation_is_charged_the_copy_price_of_what_it_creates() {
    let root = repo_root();
    let ir = emit(&root, "lower-allocation", "Alloc.alm");
    let start = ir
        .split("proc Alloc::start")
        .nth(1)
        .expect("start is in the IR");
    let charges: Vec<&str> = start
        .lines()
        .map(str::trim)
        .filter(|l| {
            l.starts_with("charge ") && l.ends_with(" copy") || l.starts_with("chargedyn copy")
        })
        .collect();

    // `array of int` of 40: the object is 1 + 40 = 41 units, so 1 + ⌈41/16⌉ = 4.
    // `array of byte` of 40: 1 + ⌈40/8⌉ = 6 units, so 1 + ⌈6/16⌉ = 2 — the byte row,
    // which counted eight times too high until `elements_units` applied it here too.
    // `Point`: 1 + 2 fields = 3 units, so 1 + ⌈3/16⌉ = 2.
    // `n` is a variable, so the last one is the run's to price.
    assert_eq!(
        charges,
        vec![
            "charge 4 copy",
            "charge 2 copy",
            "charge 2 copy",
            "chargedyn copy s4",
        ],
        "the allocation charges of [8.4], in order:\n{start}"
    );
}

/// A deferred call's argument temporaries live until the frame exits [5.1].
///
/// "Objects the recorded call refers to stay reachable until it has run", and it runs at
/// frame exit. A-011 releases an owning temporary at the end of the statement that
/// created it, and for a `defer` that statement is the one that *records* the call, not
/// the one that performs it — so `defer log(make());` released the record before `log`
/// could ever see it, which is the same mistake `ret` was fixed for earlier in Phase 3.
#[test]
fn a_deferred_calls_arguments_are_not_released_before_it_runs() {
    let root = repo_root();
    let ir = emit(&root, "lower-defer-arguments", "Deferred.alm");
    let start = ir
        .split("proc Deferred::start")
        .nth(1)
        .expect("start is in the IR");

    // The record is created, recorded, and then nothing: `ret` runs the deferred calls
    // and only then releases the frame's owners, which is the order [5.1] asks for.
    let after = start
        .split("deferrec")
        .nth(1)
        .expect("the deferred record")
        .lines()
        .skip(1)
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>();
    assert_eq!(
        after,
        vec!["ret"],
        "nothing may come between recording the call and leaving the frame:\n{start}"
    );
    assert!(
        !start.contains("release"),
        "the argument temporary must not be released in the body at all:\n{start}"
    );
    // And it is still an owner, so `ret` releases it — after the deferred calls.
    // By the slot's *kind*, not its type id: the ids shift whenever the type graph gains
    // an entry, and `std` being compiled from source added several. What the rule is
    // about is that the slot still owns.
    assert!(
        start
            .lines()
            .any(|l| l.trim().starts_with("slot 0 :") && l.trim().ends_with("owns")),
        "the temporary stays an owning slot of the frame:\n{start}"
    );
}
