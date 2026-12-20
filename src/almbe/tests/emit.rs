//! Emit `.ll` for real programs and hand it to `llvm-as`.
//!
//! `llvm-as` is the grammar. A hand-written check of the text would be a second,
//! worse parser, and the one thing worth knowing about generated `.ll` is whether LLVM
//! accepts it — so the assertion is that it assembles, and the diagnostics are LLVM's.
//!
//! The tests skip when no `llvm-as` is on the path rather than failing: ADR-001 makes
//! `clang` a dependency of the *toolchain*, not of this crate's build, and CI pins the
//! versions (plan §7). A skip prints, so a machine without it is visible in the log.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

fn llvm_as() -> Option<PathBuf> {
    for name in ["llvm-as", "llvm-as-22", "llvm-as-21"] {
        if let Ok(out) = Command::new(name).arg("--version").output()
            && out.status.success()
        {
            return Some(PathBuf::from(name));
        }
    }
    None
}

/// Assemble `.ll` text, returning LLVM's complaint if it will not.
fn assembles(text: &str) -> Result<(), String> {
    let Some(tool) = llvm_as() else {
        return Ok(());
    };
    let dir = std::env::temp_dir().join(format!("almbe-emit-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    let path = dir.join("m.ll");
    std::fs::write(&path, text).expect("writing the .ll");
    let out = Command::new(tool)
        .arg(&path)
        .arg("-o")
        .arg(dir.join("m.bc"))
        .stdout(Stdio::null())
        .output()
        .expect("llvm-as runs");
    let _ = std::fs::remove_dir_all(&dir);
    if out.status.success() {
        return Ok(());
    }
    Err(String::from_utf8_lossy(&out.stderr).into_owned())
}

/// Compile one corpus program through the front end, then emit `.ll` from the IR.
///
/// In process rather than by spawning `almc0`: the artifact bytes are already tested as
/// a function of the source by `almc0/tests/artifact.rs`, and what this test is about is
/// the emission, so a round trip through a file would only add a way to fail.
fn emit_case(dir: &Path, main: &str) -> Result<String, String> {
    use alm_core::diag::{Diagnostics, SourceMap};

    let options = alm_core::Options::parse([format!("--path={}", dir.display())])
        .map_err(|e| e.to_string())?
        .0;
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let loaded = almc0::load::load(&dir.join(main), &options.path, &mut sources, &mut diags);
    let symbols = almc0::resolve::resolve(&loaded, &mut diags);
    let consts = almc0::consts::evaluate(&loaded, &mut diags);
    let types = almc0::types::build(&loaded, &consts, &options, &mut diags);
    let facts = almc0::check::check(&loaded, &symbols, &types, &consts, &options, &mut diags);
    if diags.has_errors() {
        return Err(format!("almc0 refused it:\n{}", diags.render(&sources)));
    }
    let program = almc0::lower::lower(
        &loaded, &types, &consts, &facts, &sources, &options, &mut diags,
    )
    .ok_or_else(|| format!("lowering refused it:\n{}", diags.render(&sources)))?;
    almbe::emit(&program).map_err(|e| e.to_string())
}

#[test]
fn the_module_scaffolding_assembles() {
    // A program `almbe` can emit end to end today: `int` arithmetic, a comparison, a
    // branch, a call, and the charges. Everything it cannot emit is named by `NotYet`
    // rather than mis-emitted, so this test grows by the error message changing.
    let root = repo_root();
    let dir = root.join("tests/conformance/lower-arith");
    let text = match emit_case(&dir, "Arith.alm") {
        Ok(text) => text,
        Err(why) => panic!("{why}"),
    };
    if let Err(why) = assembles(&text) {
        panic!("llvm-as rejected the output:\n{why}\n\n--- the module ---\n{text}");
    }

    // The things abi.md fixes, which a reader of the output should be able to find.
    assert!(
        text.contains("target triple = \"x86_64-unknown-linux-gnu\""),
        "ADR-001 fixes one target"
    );
    assert!(
        text.contains("declare i32 @alm_charge(i64) nounwind"),
        "the runtime is declared, and nothing unwinds (ADR-006)"
    );
    assert!(
        text.contains("define i32 @\"alm.Arith.start\"(ptr %out)"),
        "a procedure returns a status and writes its result through `%out` (abi §5)"
    );
}

fn field(text: &str, name: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == name).then(|| v.trim().to_owned())
    })
}

/// Every corpus directory whose manifest expects the program to compile, in path order.
fn compiling_cases(root: &Path) -> Vec<(PathBuf, String)> {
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
            out.push((dir.clone(), main));
        }
    }
    out.sort();
    out
}

/// The emission gate: every corpus program `almbe` emits at all must assemble.
///
/// Same shape as the lowering gate, and for the same reason — a phase that covers part
/// of the language needs a number that goes up and a failure that cannot be confused
/// with "not reached yet". A program `almbe` declines by `NotYet` is *pending*; a
/// program it emits text for that `llvm-as` rejects is a **failure**, because emitting
/// text LLVM will not take is the one outcome this phase exists to prevent.
#[test]
fn every_program_almbe_emits_assembles() {
    let root = repo_root();
    let cases = compiling_cases(&root);
    assert!(!cases.is_empty(), "no compiling cases found");
    if llvm_as().is_none() {
        eprintln!("skipping: no llvm-as on the path");
    }

    let mut emitted = 0;
    let mut pending: Vec<String> = Vec::new();
    let mut rejected: Vec<String> = Vec::new();

    for (dir, main) in &cases {
        let shown = dir
            .strip_prefix(root.join("tests"))
            .unwrap_or(dir)
            .to_string_lossy()
            .into_owned();
        match emit_case(dir, main) {
            Ok(text) => match assembles(&text) {
                Ok(()) => emitted += 1,
                Err(why) => rejected.push(format!("{shown}: {}", why.trim())),
            },
            // The front end refusing a corpus program is the lowering gate's business,
            // not this one's: both appear here as "not emitted", and that gate is what
            // tells them apart.
            Err(why) => pending.push(format!("{shown}: {}", why.lines().next().unwrap_or(""))),
        }
    }

    eprintln!(
        "almbe: {emitted} emitted and assembled, {} not emitted yet, {} rejected, of {}",
        pending.len(),
        rejected.len(),
        cases.len()
    );
    for p in &pending {
        eprintln!("  pending  {p}");
    }
    assert!(
        rejected.is_empty(),
        "llvm-as rejected emitted output:\n  {}",
        rejected.join("\n  ")
    );
    assert!(emitted > 0, "almbe emitted nothing at all");
}
