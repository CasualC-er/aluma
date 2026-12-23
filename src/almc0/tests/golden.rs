//! Textual-IR snapshots for every corpus program that lowers.
//!
//! The other lowering tests each pin one decision. This one pins *everything else*: slot
//! numbering, place numbering, instruction order, charge placement, site indices and the
//! constant and type tables, for every program in the corpus, without anyone having to
//! name the thing being pinned in advance.
//!
//! That is the gap the verifier cannot fill. A verifier checks that an IR is *well
//! formed*; it has no opinion about which of two well-formed IRs a program means. With
//! no interpreter for an oracle (ADR-013) the only other thing that would notice a
//! silent change in lowering is a backend that does not exist yet, so until Phase 3b
//! these files are it.
//!
//! The textual form is the snapshot and not the bytes, for two reasons: a diff in it is
//! readable, which is the whole point of a snapshot a person has to approve; and
//! `tests/artifact.rs` already pins the bytes as a function of the source, so the two
//! together cover both the content and its encoding.
//!
//! To approve a change: `ALM_BLESS=1 cargo test -p almc0 --test golden`, then **read the
//! diff** before committing it. A snapshot test that is re-blessed without being read is
//! worse than no snapshot test, because it reports agreement it never checked.

use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

fn field(text: &str, name: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == name).then(|| v.trim().to_owned())
    })
}

/// Every corpus directory whose manifest expects the program to compile, in path order,
/// with the compiler options the manifest states.
///
/// The options matter to the snapshot: they are a section of the artifact (ir §2) and
/// they fold into the identity string [9.3], so a case compiled with the defaults is not
/// the artifact anyone runs. Omitting them left every snapshot claiming the default
/// limits, `--memory 9` cases included.
fn compiling_cases(root: &Path) -> Vec<(PathBuf, String, Vec<String>)> {
    let mut out = Vec::new();
    let mut stack = vec![root.join("tests")];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            if e.path().is_dir() {
                stack.push(e.path());
            }
        }
        let Ok(text) = std::fs::read_to_string(dir.join("test.manifest")) else {
            continue;
        };
        let Some(main) = field(&text, "main") else {
            continue;
        };
        if matches!(
            field(&text, "mode").as_deref(),
            Some("compile-ok") | Some("run")
        ) {
            let options = almtest::manifest::load(&dir)
                .map(|m| m.options)
                .unwrap_or_default();
            out.push((dir.clone(), main, options));
        }
    }
    out.sort();
    out
}

/// The IR text with the `std` module's own section replaced by one line.
///
/// `std` is imported into every module automatically [4.1], so its procedures are in
/// every program's artifact -- the same procedures, lowered the same way, 1,700 lines of
/// them. Keeping them in every snapshot would bury each case's own IR in text that is
/// identical across all of them, and make any change to `lib/std/std.alm` a diff against
/// seventy-six files.
///
/// It is replaced rather than dropped, so a snapshot still records *whether* `std` was
/// compiled from source. `conformance__std` is the snapshot that holds how.
const STD_CASE: &str = "conformance__std";

fn without_std(ir: &str) -> String {
    let mut out = String::with_capacity(ir.len());
    let mut skipping = false;
    for line in ir.lines() {
        if line == "module std" {
            skipping = true;
            out.push_str("module std (elided: see conformance__std.ir)\n");
            continue;
        }
        if skipping {
            // A module section ends at the next one; nothing else starts at column 0.
            if line.starts_with("module ") {
                skipping = false;
            } else {
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// The snapshot's name: the corpus path with separators flattened, so the files sort the
/// way the corpus does and a case can be found by name without a lookup table.
fn snapshot_name(root: &Path, dir: &Path) -> String {
    dir.strip_prefix(root.join("tests"))
        .unwrap_or(dir)
        .to_string_lossy()
        .replace(['/', '\\'], "__")
}

#[test]
fn the_ir_of_every_corpus_program_matches_its_snapshot() {
    let root = repo_root();
    let compiler = PathBuf::from(env!("CARGO_BIN_EXE_almc0"));
    let golden = root.join("tests/golden");
    let bless = std::env::var_os("ALM_BLESS").is_some();
    if bless {
        std::fs::create_dir_all(&golden).expect("the snapshot directory");
    }

    let cases = compiling_cases(&root);
    assert!(!cases.is_empty(), "no compiling cases found");

    let mut matched = 0;
    let mut written = 0;
    let mut pending = 0;
    let mut live: Vec<String> = Vec::new();
    let mut differ: Vec<String> = Vec::new();

    for (dir, main, options) in &cases {
        let out = Command::new(&compiler)
            .arg("--emit-ir")
            .args(options)
            .arg("--std")
            .arg(root.join("lib/std"))
            .arg("--path")
            .arg(dir)
            .arg(dir.join(main))
            .output()
            .expect("the compiler runs");
        let name = snapshot_name(&root, dir);
        let whole = String::from_utf8_lossy(&out.stdout);
        // `conformance__std` is the one case that keeps it: that snapshot *is* `std`.
        let ir = if name == STD_CASE {
            whole.into_owned()
        } else {
            without_std(&whole)
        };
        let path = golden.join(format!("{name}.ir"));

        // A program the slice does not lower yet has no snapshot: writing an empty one
        // would record the gap as if it were the answer, and the next person to close
        // the gap would be asked to approve a diff against nothing.
        if ir.trim().is_empty() {
            pending += 1;
            if path.exists() {
                differ.push(format!(
                    "{name}: has a snapshot but no longer lowers — a regression, or a \
                     snapshot to delete"
                ));
            }
            continue;
        }
        live.push(name.clone());

        match std::fs::read_to_string(&path) {
            Ok(want) if want == ir => matched += 1,
            Ok(want) => {
                if bless {
                    std::fs::write(&path, &ir).expect("writing the snapshot");
                    written += 1;
                } else {
                    differ.push(format!("{name}:\n{}", first_difference(&want, &ir)));
                }
            }
            Err(_) => {
                if bless {
                    std::fs::write(&path, &ir).expect("writing the snapshot");
                    written += 1;
                } else {
                    differ.push(format!(
                        "{name}: lowers, and has no snapshot. Run \
                         `ALM_BLESS=1 cargo test -p almc0 --test golden` and read the diff"
                    ));
                }
            }
        }
    }

    // A snapshot whose case is gone is dead weight that still passes, so it is an error
    // in its own right rather than something to notice later.
    if let Ok(entries) = std::fs::read_dir(&golden) {
        for e in entries.flatten() {
            let file = e.file_name().to_string_lossy().into_owned();
            let Some(stem) = file.strip_suffix(".ir") else {
                continue;
            };
            if !live.iter().any(|n| n == stem) {
                if bless {
                    std::fs::remove_file(e.path()).expect("removing a stale snapshot");
                } else {
                    differ.push(format!("{stem}: a snapshot with no case that lowers"));
                }
            }
        }
    }

    println!(
        "golden: {matched} matched, {written} written, {pending} not lowered yet, of {}",
        cases.len()
    );
    assert!(
        differ.is_empty(),
        "{} snapshot(s) differ:\n\n{}",
        differ.len(),
        differ.join("\n\n")
    );
    assert!(matched + written > 0, "nothing was compared at all");
}

/// The first line that differs, with its neighbours — a whole-IR dump buries the change.
fn first_difference(want: &str, got: &str) -> String {
    let (w, g): (Vec<&str>, Vec<&str>) = (want.lines().collect(), got.lines().collect());
    let at = (0..w.len().max(g.len()))
        .find(|&i| w.get(i) != g.get(i))
        .unwrap_or(0);
    let from = at.saturating_sub(3);
    let mut out = format!("first difference at line {}\n", at + 1);
    for line in &w[from..at] {
        out.push_str(&format!("   {line}\n"));
    }
    out.push_str(&format!("  -{}\n", w.get(at).unwrap_or(&"(end of file)")));
    out.push_str(&format!("  +{}\n", g.get(at).unwrap_or(&"(end of file)")));
    out
}
