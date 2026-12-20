//! The conformance matrix is a claim, so it has to be checkable.
//!
//! `tests/conformance/matrix.md` is what the project asserts about its own coverage, and
//! it is maintained by hand. It drifted once already: four rules were carried in two
//! sections under different wordings, the later one was updated when the tests landed
//! and the earlier one was not, so the same file said both `tested` and `todo` about a
//! `tap` in a message type. A matrix that is wrong in the *optimistic* direction is
//! worse than no matrix, because it is read as a reason not to write a test.
//!
//! So this checks the two things that can be checked mechanically: that every test a row
//! names exists, and that no row claims to be tested without naming one.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

/// Every `fn name(` defined anywhere under `src/`.
fn defined_functions(root: &Path) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut stack = vec![root.join("src")];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir)
            .expect("a readable directory")
            .flatten()
        {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "rs") {
                let text = std::fs::read_to_string(&p).expect("readable source");
                for line in text.lines() {
                    let line = line.trim_start();
                    let rest = line
                        .strip_prefix("pub fn ")
                        .or_else(|| line.strip_prefix("fn "))
                        .or_else(|| line.strip_prefix("pub const fn "))
                        .or_else(|| line.strip_prefix("const fn "));
                    if let Some(rest) = rest
                        && let Some(name) = rest.split(['(', '<', ' ']).next()
                        && !name.is_empty()
                    {
                        names.insert(name.to_owned());
                    }
                }
            }
        }
    }
    names
}

/// The rows of the matrix: `(rule, test cell, status cell, line number)`.
fn rows(text: &str) -> Vec<(String, String, String, usize)> {
    text.lines()
        .enumerate()
        .filter_map(|(i, line)| {
            let line = line.trim();
            if !line.starts_with('|') || line.contains("---") {
                return None;
            }
            let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
            // A section table is either `| Rule | Test | Status |` or, for the
            // section-indexed ones, `| Section | Rule | Test | Status |`.
            let (rule, test, status) = match cells.len() {
                3 => (cells[0], cells[1], cells[2]),
                4 => (cells[1], cells[2], cells[3]),
                _ => return None,
            };
            if status == "Status" {
                return None;
            }
            Some((rule.to_owned(), test.to_owned(), status.to_owned(), i + 1))
        })
        .collect()
}

#[test]
fn every_test_the_matrix_names_exists() {
    let root = repo_root();
    let text = std::fs::read_to_string(root.join("tests/conformance/matrix.md")).expect("matrix");
    let defined = defined_functions(&root);
    let corpus: BTreeSet<String> = {
        let mut out = BTreeSet::new();
        let mut stack = vec![root.join("tests")];
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(&dir).expect("readable").flatten() {
                let p = e.path();
                if p.is_dir() {
                    if p.join("test.manifest").exists()
                        && let Ok(rel) = p.strip_prefix(&root)
                    {
                        out.insert(rel.display().to_string());
                    }
                    stack.push(p);
                }
            }
        }
        out
    };

    let mut missing = Vec::new();
    let mut unsupported = Vec::new();
    for (rule, cell, status, line) in rows(&text) {
        if status.starts_with("todo") {
            continue;
        }
        let mut named_something = false;
        // Pull out every `` `...` `` reference in the test cell.
        for reference in cell.split('`').skip(1).step_by(2) {
            if let Some((_, name)) = reference.rsplit_once("::") {
                named_something = true;
                let name = name.trim_end_matches("()");
                if !defined.contains(name) {
                    missing.push(format!(
                        "matrix.md:{line} names `{name}`, which no `fn` defines — rule: {rule}"
                    ));
                }
            } else if corpus.contains(reference) || reference.starts_with("tests/") {
                named_something = true;
                // A `tests/...` path is written relative to the repo root for the
                // corpus and relative to the crate for an integration test, because
                // that is how each is referred to in conversation.
                let found = root.join(reference).exists()
                    || ["src/almc0", "src/alm-core"]
                        .iter()
                        .any(|c| root.join(c).join(reference).exists());
                if reference.starts_with("tests/") && !found {
                    missing.push(format!(
                        "matrix.md:{line} names `{reference}`, which does not exist — rule: {rule}"
                    ));
                }
            }
        }
        // A row may point at a prose justification instead ("the grammar: ..."), but it
        // must point at *something*: an em dash with a `tested` status is the drift this
        // test exists to catch.
        if !named_something && (cell == "—" || cell.is_empty()) {
            unsupported.push(format!(
                "matrix.md:{line} claims `{status}` but names no test — rule: {rule}"
            ));
        }
    }

    assert!(
        missing.is_empty() && unsupported.is_empty(),
        "the conformance matrix is out of step with the tests:\n\n{}\n{}",
        missing.join("\n"),
        unsupported.join("\n")
    );
}
