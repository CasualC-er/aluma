//! The end-to-end gate: compile a corpus program to a binary, run it, compare.
//!
//! This is the only test in the repository that runs Alúma. Everything before it checks
//! an artifact or a text; this one checks the answer, which ADR-013 makes the primary
//! signal — with no interpreter to differ from, a wrong answer is what there is.
//!
//! A case `almc0` or `almbe` cannot yet handle is **pending**, exactly as in the other
//! gates. A case that builds and gives the wrong answer is a failure.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

/// The directory cargo put this profile's binaries in — `almbe` is in it, and so is the
/// `almrt` archive, which is a dev-dependency of this crate precisely so that it is.
fn build_dir() -> PathBuf {
    Path::new(env!("CARGO_BIN_EXE_almbe"))
        .parent()
        .expect("a build directory")
        .to_path_buf()
}

struct Outcome {
    status: i32,
    stdout: String,
    stderr: String,
}

/// Compile, link and run one case. `Err` is "not buildable yet", not a failure.
fn build_and_run(m: &almtest::Manifest, work: &Path) -> Result<Outcome, String> {
    let artifact = work.join("program.almir");
    // `CARGO_BIN_EXE_*` exists only for the crate that declares the binary, so `almc0`
    // is found beside `almbe` instead. Same directory, same profile.
    let out = Command::new(build_dir().join("almc0"))
        .args(&m.options)
        .arg("-o")
        .arg(&artifact)
        .arg(m.main_path())
        .output()
        .map_err(|e| format!("almc0: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "almc0: {}",
            String::from_utf8_lossy(&out.stderr).trim().to_owned()
        ));
    }

    let binary = work.join("program");
    let runtime = build_dir().join("libalmrt.a");
    assert!(
        runtime.exists(),
        "no {} — `almrt` must be built for this test",
        runtime.display()
    );
    let out = Command::new(env!("CARGO_BIN_EXE_almbe"))
        .arg(&artifact)
        .arg("-o")
        .arg(&binary)
        .arg("--runtime")
        .arg(&runtime)
        .output()
        .map_err(|e| format!("almbe: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }

    let mut child = Command::new(&binary)
        .args(&m.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("running it: {e}"))?;
    {
        use std::io::Write;
        let stdin = child.stdin.as_mut().expect("a pipe");
        let _ = stdin.write_all(m.stdin.as_bytes());
    }
    let finished = child
        .wait_with_output()
        .map_err(|e| format!("waiting: {e}"))?;
    Ok(Outcome {
        // A signal has no exit code; report it as something no manifest can expect.
        status: finished.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&finished.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&finished.stderr).into_owned(),
    })
}

/// Every corpus directory whose manifest says `mode = run`, in path order.
fn running_cases(root: &Path) -> Vec<PathBuf> {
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
        // A manifest that will not load is collected too, so that the loop below
        // reports it. Skipping it here instead would take the program out of the gate
        // without a word: three of them vanished that way, and the count going down was
        // the only sign. A gate that can lose a case silently is not a gate.
        match almtest::manifest::load(&dir) {
            Ok(m) if m.mode == almtest::Mode::Run => out.push(dir),
            Ok(_) => {}
            Err(_) if dir.join("test.manifest").is_file() => out.push(dir),
            Err(_) => {}
        }
    }
    out.sort();
    out
}

#[test]
fn every_program_that_builds_gives_the_answer_its_manifest_states() {
    let root = repo_root();
    let cases = running_cases(&root);
    assert!(!cases.is_empty(), "no `mode = run` cases found");
    let work = std::env::temp_dir().join(format!("almbe-run-{}", std::process::id()));
    std::fs::create_dir_all(&work).expect("a scratch directory");

    let mut ran = 0;
    let mut pending: Vec<String> = Vec::new();
    let mut wrong: Vec<String> = Vec::new();

    for dir in &cases {
        let shown = dir
            .strip_prefix(root.join("tests"))
            .unwrap_or(dir)
            .to_string_lossy()
            .into_owned();
        let m = match almtest::manifest::load(dir) {
            Ok(m) => m,
            Err(e) => {
                wrong.push(format!("{shown}: unreadable manifest: {e}"));
                continue;
            }
        };
        let case = work.join(shown.replace(['/', '\\'], "__"));
        std::fs::create_dir_all(&case).expect("a case directory");
        match build_and_run(&m, &case) {
            Err(why) => pending.push(format!("{shown}: {}", why.lines().next().unwrap_or(""))),
            Ok(got) => {
                ran += 1;
                if got.status != m.exit {
                    wrong.push(format!(
                        "{shown}: exit {} where the manifest says {}",
                        got.status, m.exit
                    ));
                }
                if !m.stdout.matches(&got.stdout) {
                    wrong.push(format!(
                        "{shown}: stdout was {:?}, expected {:?}",
                        got.stdout,
                        m.stdout.text().unwrap_or("")
                    ));
                }
                if !m.stderr.matches(&got.stderr) {
                    wrong.push(format!(
                        "{shown}: stderr was {:?}, expected {:?}",
                        got.stderr,
                        m.stderr.text().unwrap_or("")
                    ));
                }
            }
        }
    }
    let _ = std::fs::remove_dir_all(&work);

    eprintln!(
        "run: {ran} built and ran, {} not buildable yet, {} wrong, of {}",
        pending.len(),
        wrong.len(),
        cases.len()
    );
    for p in &pending {
        eprintln!("  pending  {p}");
    }
    assert!(wrong.is_empty(), "wrong answers:\n  {}", wrong.join("\n  "));
    assert!(ran > 0, "nothing ran at all");
}
