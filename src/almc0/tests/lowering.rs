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
