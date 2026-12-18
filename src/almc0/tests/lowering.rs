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

/// Cases whose program the compiler rejects, with the reason stated here rather than
/// edited out of the documentation.
///
/// A case on this list is expected to *fail to compile*; if one starts compiling, this
/// test fails and says so, because a resolved conflict must not stay on the list.
const KNOWN_CONFLICTS: &[(&str, &str)] = &[(
    "a procedure cannot return one of its own `String` arguments: [7.2] makes a `ref` \
     parameter a borrow and says a borrow cannot be returned, while this example in [11] \
     and in `guide.md` §10 returns one. See QUESTIONS.md §9 — it has no defensible \
     default and is the user's to settle.",
    "", // filled in below, per directory
)];

/// The directories the conflict above applies to.
fn known_conflict(name: &str) -> Option<&'static str> {
    let is_max_example = name.ends_with("guide/036-10-modules")
        || name.ends_with("language_reference/016-hiding-a-library-name");
    is_max_example.then(|| KNOWN_CONFLICTS[0].0)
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
    let mut conflicts: Vec<String> = Vec::new();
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

        if let Some(why) = known_conflict(&name) {
            if out.status.success() {
                failures.push(format!(
                    "{name} is on the known-conflict list but now compiles; take it off \
                     the list in this test and record how it was resolved.\nThe reason \
                     given was: {why}"
                ));
            } else {
                conflicts.push(name);
            }
        } else if stderr.contains("is not valid:") {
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
        "lowering: {lowered} lowered, {} pending, {} blocked by a spec conflict, {} failed, of {}",
        pending.len(),
        conflicts.len(),
        failures.len(),
        cases.len()
    );
    for c in &conflicts {
        println!("  conflict: {c} (QUESTIONS.md §9)");
    }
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
