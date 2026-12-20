//! `almbe`: a canonical IR artifact to a native binary (ADR-001).
//!
//! Three steps, and the middle one is the only one that is ours: read and *verify* the
//! artifact, emit textual LLVM IR, then hand it to `clang` to assemble and link against
//! the `almrt` archive. ADR-001 chose textual `.ll` over the C API so that the output of
//! this stage is a file a person can read and a file the fixpoint test can compare.
//!
//! Every artifact is verified before anything is emitted (ADR-013.3). It is the trust
//! boundary: `almc0` produced this one, but `almbe` is a separate program and the whole
//! point of a canonical format is that something else may have written it.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut runtime: Option<PathBuf> = None;
    // `ALM_CC` so that a build can be pinned to one clang without every caller passing
    // `--cc`: the CI matrix tests two LLVM versions (ADR-001), and the gates invoke
    // `almbe` themselves. An explicit `--cc` still wins.
    let mut cc = std::env::var("ALM_CC").unwrap_or_else(|_| "clang".to_owned());
    let mut opt = "0".to_owned();
    let mut emit_ll = false;

    while let Some(arg) = args.next() {
        let mut take = |what: &str| {
            args.next()
                .ok_or_else(|| format!("almbe: {what} needs a value"))
        };
        let result = match arg.as_str() {
            "-o" => take("-o").map(|v| output = Some(PathBuf::from(v))),
            "--runtime" => take("--runtime").map(|v| runtime = Some(PathBuf::from(v))),
            "--cc" => take("--cc").map(|v| cc = v),
            "-O0" => {
                opt = "0".to_owned();
                Ok(())
            }
            "-O2" => {
                opt = "2".to_owned();
                Ok(())
            }
            "--emit-ll" => {
                emit_ll = true;
                Ok(())
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            other if other.starts_with('-') => Err(format!("almbe: unknown option `{other}`")),
            other => {
                input = Some(PathBuf::from(other));
                Ok(())
            }
        };
        if let Err(why) = result {
            eprintln!("{why}\n{USAGE}");
            return ExitCode::from(2);
        }
    }

    let Some(input) = input else {
        eprintln!("almbe: no input artifact\n{USAGE}");
        return ExitCode::from(2);
    };
    match run(
        &input,
        output.as_deref(),
        runtime.as_deref(),
        &cc,
        &opt,
        emit_ll,
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{why}");
            ExitCode::from(1)
        }
    }
}

const USAGE: &str = "usage: almbe <artifact> [-o <binary>] [--emit-ll] [-O0|-O2]\n\
                     \x20            [--runtime <libalmrt.a>] [--cc <clang>]";

fn run(
    input: &Path,
    output: Option<&Path>,
    runtime: Option<&Path>,
    cc: &str,
    opt: &str,
    emit_ll: bool,
) -> Result<(), String> {
    let bytes =
        std::fs::read(input).map_err(|e| format!("almbe: cannot read {}: {e}", input.display()))?;
    let program = alm_core::ir::binary::read(&bytes)
        .map_err(|e| format!("almbe: {} is not a valid artifact: {e}", input.display()))?;
    // Before anything is emitted: a backend that trusts its input produces a binary
    // whose misbehaviour is attributed to the program (ADR-013.3).
    let faults = alm_core::ir::verify::verify(&program);
    if !faults.is_empty() {
        let listed: Vec<String> = faults.iter().map(ToString::to_string).collect();
        return Err(format!(
            "almbe: {} does not verify:\n  {}",
            input.display(),
            listed.join("\n  ")
        ));
    }
    let text = almbe::emit(&program).map_err(|e| format!("almbe: {e}"))?;

    if emit_ll {
        match output {
            Some(path) => std::fs::write(path, &text)
                .map_err(|e| format!("almbe: cannot write {}: {e}", path.display()))?,
            None => print!("{text}"),
        }
        return Ok(());
    }

    let Some(output) = output else {
        return Err("almbe: -o is required unless --emit-ll is given".to_owned());
    };
    let Some(runtime) = runtime else {
        // Not a default path: the archive's location is the build system's business, and
        // guessing one would make the error "undefined reference to alm_task" instead of
        // a sentence that says what is missing.
        return Err("almbe: --runtime <libalmrt.a> is required to link".to_owned());
    };
    // A program with no `start` is a module set and not a program [9.1]. Said here
    // rather than at emission, because emitting a fragment is meaningful and linking one
    // is not.
    if !text.contains(&format!("define i32 @{}(", alm_core::abi::sym::START)) {
        return Err(
            "almbe: this program declares no `start`, so there is nothing to run [9.1]".to_owned(),
        );
    }

    let ll = output.with_extension("ll");
    std::fs::write(&ll, &text).map_err(|e| format!("almbe: cannot write {}: {e}", ll.display()))?;
    let status = Command::new(cc)
        .arg(format!("-O{opt}"))
        // The module states its target triple (ADR-001 fixes one target), and the host
        // `clang` may be configured for a vendor spelling of the same machine. The
        // override is intended, so the warning about it is not news.
        .arg("-Wno-override-module")
        .arg(&ll)
        .arg(runtime)
        .arg("-o")
        .arg(output)
        .arg("-lm")
        .status()
        .map_err(|e| format!("almbe: cannot run {cc}: {e}"))?;
    if !status.success() {
        return Err(format!("almbe: {cc} failed on {}", ll.display()));
    }
    Ok(())
}
