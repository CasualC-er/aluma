//! The artifact's canonical form, checked on real programs rather than on fixtures.
//!
//! `binary::write` had unit tests from the day it was written, and they proved it
//! round-trips a hand-built program. What they could not prove is the property the
//! bootstrap actually depends on: that **the bytes are a function of the source**. The
//! fixpoint test of M8 is `almc.2.ir == almc.3.ir`, a byte comparison, and the
//! `almc0`-vs-`almc` differential is another. Both are meaningless if anything about the
//! host — a path, a clock, the iteration order of a map — reaches the file.
//!
//! So this compiles the corpus for real, through the driver, and checks the three ways
//! that could fail.

use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

/// A directory of this test's own. Named per test as well as per process, because the
/// tests in one file share a process and each one cleans up after itself.
fn scratch(who: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("alm-artifact-{}-{who}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}

fn field(text: &str, name: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == name).then(|| v.trim().to_owned())
    })
}

/// Every corpus directory whose program is expected to compile.
fn cases(root: &Path) -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    let mut stack = vec![root.join("tests")];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).expect("readable").flatten() {
            if e.path().is_dir() {
                stack.push(e.path());
            }
        }
        let Ok(text) = std::fs::read_to_string(dir.join("test.manifest")) else {
            continue;
        };
        if !matches!(
            field(&text, "mode").as_deref(),
            Some("compile-ok") | Some("run")
        ) {
            continue;
        }
        if let Some(main) = field(&text, "main") {
            out.push((dir.clone(), main));
        }
    }
    out.sort();
    out
}

/// Compile `dir/main` with `--path path`, writing the artifact to `to`.
fn compile(compiler: &Path, dir: &Path, main: &str, path: &Path, to: &Path) -> Option<Vec<u8>> {
    let _ = std::fs::remove_file(to);
    let out = Command::new(compiler)
        .arg("-o")
        .arg(to)
        .arg("--path")
        .arg(path)
        // The standard library, as every other gate passes it: `lib/std` declares
        // `stringEqual` and the rest of [9.4], and a program that gives one of them to a
        // generic module as an argument calls a procedure that is only there with it.
        .arg("--std")
        .arg(repo_root().join("lib/std"))
        .arg(dir.join(main))
        .output()
        .expect("the compiler runs");
    let stderr = String::from_utf8_lossy(&out.stderr);
    // A program the rest of Phase 3 has not reached yet says so and writes nothing; the
    // lowering gate is what tracks those, and half an artifact would prove nothing here.
    if stderr.contains("does not lower") {
        return None;
    }
    assert!(
        out.status.success(),
        "{} did not compile:\n{stderr}",
        dir.display()
    );
    std::fs::read(to).ok()
}

#[test]
fn the_artifact_is_a_function_of_the_source() {
    let root = repo_root();
    let compiler = PathBuf::from(env!("CARGO_BIN_EXE_almc0"));
    let work = scratch("source");
    let mut written = 0;

    for (dir, main) in cases(&root) {
        let a = work.join("a.almir");
        let b = work.join("b.almir");

        let Some(first) = compile(&compiler, &dir, &main, &dir, &a) else {
            continue;
        };
        written += 1;

        // 1. Twice from the same place: identical. Catches a clock, a random seed, and
        //    anything read from the environment.
        let second = compile(&compiler, &dir, &main, &dir, &b).expect("the second run");
        assert_eq!(
            first,
            second,
            "{} compiled twice to different bytes",
            dir.display()
        );

        // 2. From a copy of the sources under a different path: identical. This is the
        //    one ADR-008 is about — the artifact may not record where the tree lives,
        //    and a diagnostic or a snippet that leaked a path would show up here.
        let copy = work
            .join("elsewhere")
            .join(dir.file_name().expect("a name"));
        let _ = std::fs::remove_dir_all(work.join("elsewhere"));
        std::fs::create_dir_all(&copy).expect("a copy directory");
        for e in std::fs::read_dir(&dir).expect("readable").flatten() {
            if e.path().is_file() {
                std::fs::copy(e.path(), copy.join(e.file_name())).expect("copied");
            }
        }
        let moved = compile(&compiler, &copy, &main, &copy, &b).expect("the moved run");
        assert_eq!(
            first,
            moved,
            "{} compiled to different bytes from a different directory; something in \
             the artifact depends on where the source lives (ADR-008)",
            dir.display()
        );

        // 3. The bytes survive a read and a second write unchanged, and what comes back
        //    verifies. `read` is the trust boundary (§8), so a program that cannot make
        //    the round trip is one `almbe` could not load.
        let back = alm_core::ir::binary::read(&first)
            .unwrap_or_else(|e| panic!("{} did not read back: {e:?}", dir.display()));
        assert_eq!(
            alm_core::ir::verify::verify(&back),
            vec![],
            "{} does not verify after a round trip",
            dir.display()
        );
        assert_eq!(
            alm_core::ir::binary::write(&back),
            first,
            "{} does not re-serialize to the same bytes",
            dir.display()
        );
    }

    println!("artifact: {written} programs written and compared");
    assert!(written > 0, "no artifact was written at all");
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn the_artifact_carries_the_options_that_shaped_it() {
    // [8.4]: the option values "are part of the program's identity, so a replay must use
    // the same ones". Two runs differing only in an option must therefore differ in the
    // artifact — otherwise the identity is not in the file and a replay cannot check it.
    let root = repo_root();
    let compiler = PathBuf::from(env!("CARGO_BIN_EXE_almc0"));
    let work = scratch("options");
    let dir = root.join("tests/conformance/lower-exceptions");

    let plain = work.join("plain.almir");
    let strict = work.join("strict.almir");
    let base = compile(&compiler, &dir, "Unwind.alm", &dir, &plain).expect("an artifact");

    let out = Command::new(&compiler)
        .arg("-o")
        .arg(&strict)
        .arg("--steps")
        .arg("12345")
        .arg("--path")
        .arg(&dir)
        .arg("--std")
        .arg(root.join("lib/std"))
        .arg(dir.join("Unwind.alm"))
        .output()
        .expect("the compiler runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let other = std::fs::read(&strict).expect("the second artifact");

    assert_ne!(
        base, other,
        "a different `--steps` must change the artifact: the options are part of the \
         program's identity [8.4]"
    );
    let _ = std::fs::remove_dir_all(&work);
}
