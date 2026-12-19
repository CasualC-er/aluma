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
