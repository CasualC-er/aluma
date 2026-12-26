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
use std::time::{Duration, Instant};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

/// Where this compiler's own `std.alm` lives, for `--std`.
///
/// Passed on every compile, not only by the cases that need it: `std` is imported into
/// every module automatically [4.1], so a gate that supplied it selectively would be
/// testing two different standard libraries.
fn std_dir() -> PathBuf {
    repo_root().join("lib/std")
}

/// The directory cargo put this profile's binaries in — `almbe` and `almc0` are in it.
fn build_dir() -> PathBuf {
    Path::new(env!("CARGO_BIN_EXE_almbe"))
        .parent()
        .expect("a build directory")
        .to_path_buf()
}

/// Build a package of this workspace, once per process, and answer nothing.
///
/// Cargo's own lock is not held while tests run, so a nested build is safe; a failure to
/// build is a failure of the gate and not a pending case.
fn cargo_build(package: &str) {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let profile = if cfg!(debug_assertions) {
        "dev"
    } else {
        "release"
    };
    let out = Command::new(cargo)
        .arg("build")
        .arg("--profile")
        .arg(profile)
        .arg("-p")
        .arg(package)
        .current_dir(repo_root())
        .output()
        .unwrap_or_else(|e| panic!("cargo, to build {package}: {e}"));
    assert!(
        out.status.success(),
        "`cargo build -p {package}` failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The `almc0` binary, built here for the same reason the archive is.
///
/// It is found by path and not through `CARGO_BIN_EXE_almc0`, which exists only for the
/// crate that declares it -- so cargo has no reason to rebuild it when these tests run,
/// and a change to the *compiler* was invisible between one `cargo build -p almc0` and
/// the next. That cost a mutation test: removing the conversion of a `tap` argument to a
/// polymorphic built-in left the gate reporting 0 wrong, from a compiler built before the
/// removal.
fn compiler() -> PathBuf {
    static ONCE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    ONCE.get_or_init(|| {
        cargo_build("almc0");
        let binary = build_dir().join("almc0");
        assert!(binary.exists(), "no {} after building it", binary.display());
        binary
    })
    .clone()
}

/// The `almrt` archive the generated binary links against, built here.
///
/// A dev-dependency on `almrt` is **not** enough, which cost a mutation test: `almrt` is
/// `crate-type = ["staticlib", "rlib"]`, and a dependency builds the rlib. The `.a` is
/// produced only by building the package, so between one `cargo build -p almrt` and the
/// next every change to the runtime is invisible here — the gate reports 0 wrong while
/// running a binary from before the change. Existence was all this used to check.
///
/// Built once per process. Cargo's own lock is not held while tests run, so a nested
/// build is safe; a failure to build is a failure of the gate, not a pending case.
fn runtime_archive() -> PathBuf {
    static ONCE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    ONCE.get_or_init(|| {
        cargo_build("almrt");
        let archive = build_dir().join("libalmrt.a");
        assert!(
            archive.exists(),
            "no {} after building `almrt`",
            archive.display()
        );
        archive
    })
    .clone()
}

/// Why a case produced no answer.
///
/// The two are not the same thing and must not land in the same bucket: a `Pending` is
/// the schedule speaking — a feature this compiler does not have yet — while a `Failed`
/// is a defect. A timeout reported as pending is a hang that looks like progress.
enum Trouble {
    Pending(String),
    Failed(String),
}

#[derive(PartialEq, Eq)]
struct Outcome {
    status: i32,
    stdout: String,
    stderr: String,
}

/// Compile, link and run one case. `Err` is "not buildable yet", not a failure.
fn build_and_run(m: &almtest::Manifest, work: &Path) -> Result<Outcome, Trouble> {
    build_and_run_at(m, work, "-O0")
}

/// The same, at a named optimisation level.
///
/// The level is the backend's only argument that is not a path: ADR-013.2 requires the
/// two pipelines to agree on every corpus program, so the harness that checks it builds
/// each one twice through exactly this function.
fn build_and_run_at(m: &almtest::Manifest, work: &Path, level: &str) -> Result<Outcome, Trouble> {
    let binary = build_at(m, work, level, &[])?;
    run_binary(m, &binary, work, &[])
}

/// Compile and link one case, and answer the binary. `Err` is "not buildable yet".
///
/// `extra` goes to the compiler after the manifest's own options, for the property test that
/// sweeps `--steps`. Last, so that it wins where the two name the same option -- and a case
/// that names one the sweep also names is excluded from the sweep rather than overridden,
/// because its answer is *about* the option (8.4 makes them part of the program's identity).
fn build_at(
    m: &almtest::Manifest,
    work: &Path,
    level: &str,
    extra: &[String],
) -> Result<PathBuf, Trouble> {
    let artifact = work.join("program.almir");
    let out = Command::new(compiler())
        .args(&m.options)
        .args(extra)
        .arg("--std")
        .arg(std_dir())
        .arg("-o")
        .arg(&artifact)
        .arg(m.main_path())
        .output()
        .map_err(|e| Trouble::Failed(format!("almc0: {e}")))?;
    if !out.status.success() {
        return Err(Trouble::Pending(format!(
            "almc0: {}",
            String::from_utf8_lossy(&out.stderr).trim().to_owned()
        )));
    }

    let binary = work.join("program");
    let runtime = runtime_archive();
    let out = Command::new(env!("CARGO_BIN_EXE_almbe"))
        .arg(&artifact)
        .arg(level)
        .arg("-o")
        .arg(&binary)
        .arg("--runtime")
        .arg(&runtime)
        .output()
        .map_err(|e| Trouble::Failed(format!("almbe: {e}")))?;
    if !out.status.success() {
        return Err(Trouble::Pending(
            String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        ));
    }
    Ok(binary)
}

/// Run a built binary and collect its answer.
///
/// `env` is set in the program's environment. Only `ALM_JITTER` uses it: the runtime reads
/// that to perturb the thread interleaving, which changes no semantics -- a compiler option
/// would be part of the program's identity [8.4], and this must not be.
fn run_binary(
    m: &almtest::Manifest,
    binary: &Path,
    work: &Path,
    env: &[(&str, String)],
) -> Result<Outcome, Trouble> {
    let mut child = Command::new(binary)
        .envs(env.iter().map(|(k, v)| (*k, v.clone())))
        .args(&m.args)
        // In the case's own directory, not the suite's. [9.3]'s programs make files, and
        // a relative path in one would otherwise land in the repository -- and two cases
        // using the same name would see each other's.
        .current_dir(work)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Trouble::Failed(format!("running it: {e}")))?;
    {
        use std::io::Write;
        // `take`, not `as_mut`: the handle is dropped at the end of this block, which
        // closes the write end. Kept open, a program that reads to end of input never
        // sees one -- `readLine` answers `nil` "at end of input" [9.2] and the pipe has
        // no end while the parent still holds it, so the first corpus program to read
        // standard input simply hung. The 20-second deadline below reported it, which is
        // the only reason it was a failing case and not a stopped suite.
        let mut stdin = child.stdin.take().expect("a pipe");
        let _ = stdin.write_all(m.stdin.as_bytes());
    }
    // A corpus program is meant to finish. One that does not is a failure of the thing
    // under test, and without a deadline it is a failure of the *gate*: a mutation of
    // the budget refresh turned `run-out-of-steps-caught` into an endless loop and the
    // whole suite simply stopped, with no output and nothing naming the case.
    wait_or_kill(&mut child, Duration::from_secs(20), &m.signals)?;
    let finished = child
        .wait_with_output()
        .map_err(|e| Trouble::Failed(format!("waiting: {e}")))?;
    Ok(Outcome {
        // A signal has no exit code; report it as something no manifest can expect.
        status: finished.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&finished.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&finished.stderr).into_owned(),
    })
}

/// Send one signal to a running program, for a manifest's `signal` key.
///
/// Through `kill(1)` and not `kill(2)`: `almbe` forbids unsafe code, so the crate cannot
/// declare the C function the way `almrt` declares `signal`. The gate already runs `clang`
/// from the path, so one more tool from it is the cost of keeping that lint, and the lint
/// is worth more than this -- `almbe` emits text and spawns a compiler, and nothing in it
/// should ever need a raw pointer.
fn send_signal(pid: i32, number: i32) -> Result<(), Trouble> {
    let name = match number {
        2 => "INT",
        15 => "TERM",
        // `Manifest` accepts those two and nothing else, so this is unreachable from a
        // manifest; it is here because a number with no name is not a signal to send.
        other => return Err(Trouble::Failed(format!("signal {other} has no name"))),
    };
    let out = Command::new("kill")
        .arg("-s")
        .arg(name)
        .arg(pid.to_string())
        .output()
        .map_err(|e| Trouble::Failed(format!("kill: {e}")))?;
    if out.status.success() {
        return Ok(());
    }
    Err(Trouble::Failed(format!(
        "could not send {name} to the program: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    )))
}

/// Wait for a child, sending it the manifest's signals on the way, and killing it if it
/// outlives the deadline.
///
/// Polled rather than blocked on, because `std` has no timed wait. The interval is short
/// enough that a program which finishes normally is not measurably delayed and long
/// enough that the poll costs nothing against a 20-second deadline.
///
/// The signals are sent from this loop rather than from a thread of their own, and that is
/// not a simplification: the loop is the one place that knows the child is still running. A
/// thread sleeping on a deadline could wake after the child had exited and signal a pid the
/// system had given to something else.
fn wait_or_kill(
    child: &mut std::process::Child,
    limit: Duration,
    signals: &[almtest::manifest::Signal],
) -> Result<(), Trouble> {
    let started = Instant::now();
    let deadline = started + limit;
    let pid = i32::try_from(child.id()).unwrap_or(-1);
    let mut sent = vec![false; signals.len()];
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return Ok(()),
            Ok(None) => {}
            Err(e) => return Err(Trouble::Failed(format!("waiting: {e}"))),
        }
        // After `try_wait` said the child is still there, so the pid is still its own.
        for (i, s) in signals.iter().enumerate() {
            if !sent[i] && started.elapsed() >= Duration::from_millis(s.after_ms) {
                sent[i] = true;
                send_signal(pid, s.number)?;
            }
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Trouble::Failed(format!(
                "did not finish within {}s",
                limit.as_secs()
            )));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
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
            Err(Trouble::Pending(why)) => {
                pending.push(format!("{shown}: {}", why.lines().next().unwrap_or("")));
            }
            Err(Trouble::Failed(why)) => {
                // A case its manifest marks `pending` is allowed to fail, and only in the
                // way the marker names. A *timeout* is what the one such case does today,
                // and a timeout reported as pending would be a hang that looks like
                // progress -- so the reason is printed with it rather than swallowed.
                match &m.pending {
                    Some(reason) => pending.push(format!("{shown}: {reason} ({why})")),
                    None => wrong.push(format!("{shown}: {why}")),
                }
            }
            Ok(got) => {
                // The other half of the marker: a case that is marked pending and now
                // gives its manifest's answer has had its slice arrive, and the marker has
                // to come off. Left in, it would hide the case from the gate for good.
                if let Some(reason) = &m.pending {
                    let right = m.exit.is_none_or(|want| got.status == want)
                        && m.stdout.matches(&got.stdout)
                        && m.stderr.matches(&got.stderr);
                    if right {
                        wrong.push(format!(
                            "{shown}: marked `pending = {reason}` and now gives the answer \
                             its manifest states -- remove the marker"
                        ));
                    } else {
                        pending.push(format!("{shown}: {reason}"));
                    }
                    continue;
                }
                ran += 1;
                if m.exit.is_some_and(|want| got.status != want) {
                    wrong.push(format!(
                        "{shown}: exit {} where the manifest says {}",
                        got.status,
                        m.exit.unwrap_or_default()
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

/// ADR-013.2: `-O0` and `-O2` must give the same answer, byte for byte.
///
/// This is what checks abi §8's attribute list. Every rule there is a way to make an
/// observable behaviour disappear — a hoisted step counter charges once instead of "each
/// time" [8.4], a sunk frame store releases the wrong graph, a hoisted site update names
/// the wrong expression in a report — and every one of them shows up here and almost
/// nowhere else, because at `-O0` nothing moves.
///
/// Expecting *identical* output rather than merely two passing runs is what [8.7.2]
/// permits: the language is deterministic given the same outside events. Nothing in the
/// corpus yet draws on time or randomness; when something does it will need `--seed` and
/// a replay log, or to be left out of this harness by name.
#[test]
fn the_two_optimisation_levels_give_the_same_answer() {
    let root = repo_root();
    let cases = running_cases(&root);
    assert!(!cases.is_empty(), "no `mode = run` cases found");
    let work = std::env::temp_dir().join(format!("almbe-diff-{}", std::process::id()));
    std::fs::create_dir_all(&work).expect("a scratch directory");

    let mut compared = 0;
    let mut differ: Vec<String> = Vec::new();
    for dir in &cases {
        let shown = dir
            .strip_prefix(root.join("tests"))
            .unwrap_or(dir)
            .to_string_lossy()
            .into_owned();
        let Ok(m) = almtest::manifest::load(dir) else {
            // Reported by the gate above; not this harness's business.
            continue;
        };
        if m.pending.is_some() {
            // A case whose manifest marks it pending does not give its answer at either
            // level yet, so there is nothing for the two to agree or disagree about. The
            // gate above is where the marker is held to account.
            continue;
        }
        let mut answers = Vec::new();
        for level in ["-O0", "-O2"] {
            let case = work.join(format!("{}{level}", shown.replace(['/', '\\'], "__")));
            std::fs::create_dir_all(&case).expect("a case directory");
            match build_and_run_at(&m, &case, level) {
                Ok(got) => answers.push(got),
                // A case neither level can build is the other gate's pending list. One
                // that *one* level cannot build is a difference of its own.
                Err(Trouble::Pending(_)) => break,
                Err(Trouble::Failed(why)) => {
                    differ.push(format!("{shown}: at {level}, {why}"));
                    break;
                }
            }
        }
        let [zero, two] = answers.as_slice() else {
            continue;
        };
        compared += 1;
        if zero.status != two.status {
            differ.push(format!(
                "{shown}: exit {} at -O0, {} at -O2",
                zero.status, two.status
            ));
        }
        if zero.stdout != two.stdout {
            differ.push(format!(
                "{shown}: stdout {:?} at -O0, {:?} at -O2",
                zero.stdout, two.stdout
            ));
        }
        if zero.stderr != two.stderr {
            differ.push(format!(
                "{shown}: stderr {:?} at -O0, {:?} at -O2",
                zero.stderr, two.stderr
            ));
        }
    }
    let _ = std::fs::remove_dir_all(&work);
    eprintln!(
        "differential: {compared} programs compared at -O0 and -O2, {} differ",
        differ.len()
    );
    assert!(
        differ.is_empty(),
        "the two pipelines disagree:\n  {}",
        differ.join("\n  ")
    );
    assert!(compared > 0, "nothing was compared at all");
}

/// Every entry point §7 declares is a symbol the runtime actually defines.
///
/// `almbe` emits a `declare` for all of them into every module, and LLVM is content with a
/// declaration nobody calls — so a name in `abi::sym::ALL` that the runtime never defines
/// sits there assembling cleanly until the day something emits a call to it, and then it is
/// a link error in whatever program first used that feature. `alm_yield` was such a name:
/// declared in §7's table, never defined, left behind when the budget park moved into
/// `alm_charge` (abi §7). The archive is the only honest witness, so the test reads it.
/// Cases the two property tests below both skip, with the reason.
///
/// `None` means run it.
fn why_not_a_property_case(m: &almtest::Manifest, shown: &str) -> Option<&'static str> {
    if m.pending.is_some() {
        // A case that does not give its answer yet has no answer to be stable.
        return Some("pending");
    }
    if !m.signals.is_empty() {
        // A signal arrives at a wall-clock time, so what it interrupts depends on how far
        // the program got -- which is the one thing these tests deliberately move around.
        // [8.11] does not promise the same answer for a signal that landed somewhere else.
        return Some("signalled");
    }
    let _ = shown;
    None
}

/// [8.3]: the tasks of a round run on real threads in an unspecified order, and every
/// ordering a program can see is fixed at the boundary instead. So the same program must
/// give the same answer however the threads interleaved.
///
/// **Many runs alone do not test this.** A machine takes the same path through a race
/// nearly every time: with step 1's sort removed -- so that output order follows the
/// `spawn` race rather than the task numbers -- ten plain runs of `run-output-order` all
/// gave the same wrong answer, and three jitter seeds in ten gave a different one. That is
/// the whole reason the runtime has an `ALM_JITTER` hook, and why this test sets it.
///
/// One build per case and several runs: the jitter is an environment variable, so nothing
/// is recompiled and the cost is the runs.
#[test]
fn every_program_gives_the_same_answer_under_a_perturbed_interleaving() {
    let root = repo_root();
    let cases = running_cases(&root);
    assert!(!cases.is_empty(), "no `mode = run` cases found");
    let work = std::env::temp_dir().join(format!("almbe-jitter-{}", std::process::id()));
    std::fs::create_dir_all(&work).expect("a scratch directory");

    // Fixed seeds, so a failure is reproducible: the test names the seed that broke it and
    // `ALM_JITTER=<seed>` on the same binary is the repro. Five, because the interleaving
    // the operating system gives is itself different each run, so these are five *extra*
    // perturbations rather than five samples of the whole space.
    const SEEDS: [u64; 5] = [1, 2, 3, 5, 8];

    let mut checked = 0;
    let mut compared = 0;
    let mut differ: Vec<String> = Vec::new();
    for dir in &cases {
        let shown = dir
            .strip_prefix(root.join("tests"))
            .unwrap_or(dir)
            .to_string_lossy()
            .into_owned();
        let Ok(m) = almtest::manifest::load(dir) else {
            continue;
        };
        if why_not_a_property_case(&m, &shown).is_some() {
            continue;
        }
        let case = work.join(shown.replace(['/', '\\'], "__"));
        std::fs::create_dir_all(&case).expect("a case directory");
        let binary = match build_at(&m, &case, "-O0", &[]) {
            Ok(b) => b,
            // Not buildable yet is the other gate's business.
            Err(Trouble::Pending(_)) => continue,
            Err(Trouble::Failed(why)) => {
                differ.push(format!("{shown}: {why}"));
                continue;
            }
        };
        let mut first: Option<Outcome> = None;
        for seed in SEEDS {
            // Counted here rather than from the seed list, so the number printed is the
            // comparisons actually made and not the ones the test intended.
            if first.is_some() {
                compared += 1;
            }
            let env = [("ALM_JITTER", seed.to_string())];
            let got = match run_binary(&m, &binary, &case, &env) {
                Ok(got) => got,
                Err(Trouble::Pending(_)) => break,
                Err(Trouble::Failed(why)) => {
                    differ.push(format!("{shown}: at ALM_JITTER={seed}, {why}"));
                    break;
                }
            };
            match &first {
                None => first = Some(got),
                Some(want) if *want == got => {}
                Some(want) => {
                    differ.push(format!(
                        "{shown}: ALM_JITTER={seed} gave exit {} {:?} {:?}, \
                         the first seed gave exit {} {:?} {:?}",
                        got.status, got.stdout, got.stderr, want.status, want.stdout, want.stderr
                    ));
                    break;
                }
            }
        }
        if first.is_some() {
            checked += 1;
        }
    }
    let _ = std::fs::remove_dir_all(&work);
    println!(
        "interleaving: {checked} programs, {compared} schedule comparisons, {} differ",
        differ.len()
    );
    assert!(
        compared >= checked * (SEEDS.len() - 1),
        "{compared} comparisons over {checked} programs is fewer than one per extra seed: \
         some runs did not happen"
    );
    assert!(
        differ.is_empty(),
        "answers depend on the schedule:\n{}",
        differ.join("\n")
    );
}

/// D14, and [8.4]: "a run that raises no `OutOfSteps` gives the same results for every value
/// of `--steps`" under `--strict-steps`.
///
/// The plan calls this "the cheapest real check on the determinism story", and it is: the
/// budget is the one compiler option that changes *when* a task yields, so a program whose
/// answer depends on the budget is a program whose answer depends on the schedule.
///
/// **`--strict-steps` is the whole precondition, and it is load-bearing.** Dropping it from
/// the sweep makes this test fail: `run-grace-counter` depends on the budget *stop* to
/// advance [8.11]'s counter, so at a hundred-million-step budget the task never yields and
/// the program does not finish. Without strict steps a budget is a time slice, and which
/// round a thing happens in is observable -- [8.4] promises invariance only under the
/// option, and that is exactly why.
///
/// A case that raises `OutOfSteps` at some budget is excluded at that budget and not
/// failed -- the claim is about runs that do not raise. A case whose own options name
/// `--steps` or `--strict-steps` is excluded altogether: its answer is *about* the budget,
/// which is what [8.4] makes part of the program's identity.
#[test]
fn strict_steps_gives_the_same_answer_for_every_budget() {
    let root = repo_root();
    let cases = running_cases(&root);
    assert!(!cases.is_empty(), "no `mode = run` cases found");
    let work = std::env::temp_dir().join(format!("almbe-steps-{}", std::process::id()));
    std::fs::create_dir_all(&work).expect("a scratch directory");

    // Three budgets spanning four orders of magnitude. A small one that most programs
    // exceed, one that most fit in, and one nothing reaches.
    const BUDGETS: [&str; 3] = ["10000", "1000000", "100000000"];

    let mut checked = 0;
    let mut compared = 0;
    let mut raised = 0;
    let mut differ: Vec<String> = Vec::new();
    for dir in &cases {
        let shown = dir
            .strip_prefix(root.join("tests"))
            .unwrap_or(dir)
            .to_string_lossy()
            .into_owned();
        let Ok(m) = almtest::manifest::load(dir) else {
            continue;
        };
        if why_not_a_property_case(&m, &shown).is_some() {
            continue;
        }
        if m.options
            .iter()
            .any(|o| o == "--steps" || o == "--strict-steps")
        {
            continue;
        }
        let mut first: Option<(Outcome, &str)> = None;
        for budget in BUDGETS {
            let case = work.join(format!("{}__{budget}", shown.replace(['/', '\\'], "__")));
            std::fs::create_dir_all(&case).expect("a case directory");
            let extra = vec![
                "--strict-steps".to_owned(),
                "--steps".to_owned(),
                budget.to_owned(),
            ];
            let got = match build_at(&m, &case, "-O0", &extra)
                .and_then(|b| run_binary(&m, &b, &case, &[]))
            {
                Ok(got) => got,
                Err(Trouble::Pending(_)) => break,
                Err(Trouble::Failed(why)) => {
                    differ.push(format!("{shown}: at --steps {budget}, {why}"));
                    break;
                }
            };
            // "a run that raises no `OutOfSteps`" -- so a run that did is not a run this
            // claim is about, at that budget.
            if got.stderr.contains("OutOfSteps") {
                raised += 1;
                continue;
            }
            if first.is_some() {
                compared += 1;
            }
            match &first {
                None => first = Some((got, budget)),
                Some((want, _)) if *want == got => {}
                Some((want, at)) => {
                    differ.push(format!(
                        "{shown}: --steps {budget} gave exit {} {:?} {:?}, \
                         --steps {at} gave exit {} {:?} {:?}",
                        got.status, got.stdout, got.stderr, want.status, want.stdout, want.stderr
                    ));
                    break;
                }
            }
        }
        if first.is_some() {
            checked += 1;
        }
    }
    let _ = std::fs::remove_dir_all(&work);
    // The counts are printed because the pass is only as strong as them: a sweep where
    // every program raised `OutOfSteps` at every budget but one would compare nothing and
    // still pass. `compared` is the number of answers actually held against another.
    println!(
        "strict steps: {checked} programs at {} budgets, {compared} comparisons, \
         {raised} runs raised OutOfSteps, {} differ",
        BUDGETS.len(),
        differ.len()
    );
    assert!(
        compared >= checked,
        "{compared} comparisons over {checked} programs: most programs were compared at \
         only one budget, so the sweep tested almost nothing"
    );
    assert!(
        differ.is_empty(),
        "answers depend on the step budget:\n{}",
        differ.join("\n")
    );
}

#[test]
fn every_entry_point_the_abi_declares_is_defined_by_the_runtime() {
    let archive = runtime_archive();
    let out = Command::new("nm")
        .arg("--defined-only")
        .arg(&archive)
        .output()
        .expect("nm runs");
    assert!(out.status.success(), "nm failed on {}", archive.display());
    let defined = String::from_utf8_lossy(&out.stdout);
    let missing: Vec<&str> = alm_core::abi::sym::ALL
        .iter()
        .copied()
        // Word boundaries matter: `alm_release` is a prefix of `alm_release_inline`, and a
        // plain `contains` would call the first one defined because the second is.
        .filter(|name| {
            !defined
                .lines()
                .any(|line| line.split_whitespace().next_back() == Some(name))
        })
        .collect();
    assert!(
        missing.is_empty(),
        "declared in abi §7 but not defined in {}: {missing:?}",
        archive.display()
    );
}
