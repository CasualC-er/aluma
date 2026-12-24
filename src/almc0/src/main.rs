//! The `almc0` driver.
//!
//! Usage:
//!
//! ```text
//! almc0 [options] <module.alm> [more modules...]
//! ```
//!
//! Options are those of [8.9], parsed by `alm_core::Options`, which is the one
//! definition of them shared with the backend and the runtime: their values are part of
//! a program's identity [8.4], so nothing here may invent or default them separately.
//!
//! Three switches are **not** [8.9]'s, because they change what the compiler does and
//! not what the program does, and ADR-008 keeps a host path out of the artifact:
//!
//! | Switch | Meaning |
//! |---|---|
//! | `--emit-ir` | print the IR as text instead of writing it |
//! | `-o <file>` | write the canonical binary artifact of ir §7 |
//! | `--std <dir>` | where this compiler's own `std.alm` is [9.4] |
//!
//! `--std` has no default and is separate from `--path`: see `take_std`.
//!
//! ## Exit status
//!
//! | Status | Meaning |
//! |---|---|
//! | 0 | no diagnostics |
//! | 1 | the source was rejected |
//! | 2 | the compiler was invoked wrongly: a bad option, or a file it cannot read |
//!
//! 1 and 2 are kept apart so that the conformance harness can tell "the compiler
//! correctly rejected this program" from "the test is broken". Nothing is written to
//! standard output: the IR is a file, and diagnostics belong on standard error.

use std::process::ExitCode;

use alm_core::diag::{Diagnostics, SourceMap};
use alm_core::options::Options;
use almc0::{
    check::check, consts::evaluate, load::load, lower::lower, resolve::resolve, types::build,
};

/// Take `--std <dir>` out of the argument list.
///
/// A driver switch, not one of [8.9]'s: it says where *this compiler's* own library
/// lives, which is not part of the program. It is separate from `--path` on purpose --
/// `--path` defaults to the main module's directory, so a program that happened to sit
/// beside a `std.alm` would otherwise replace the standard library with it, and [4.1]
/// says `std` "cannot be declared". `Net` may be replaced that way; `std` may not.
///
/// No default, for the same reason `almbe --runtime` has none: a guessed path turns a
/// missing library into a puzzling error somewhere downstream instead of a sentence.
fn take_std(argv: &mut Vec<String>) -> Result<Option<String>, String> {
    let Some(at) = argv.iter().position(|a| a == "--std") else {
        return Ok(None);
    };
    if at + 1 >= argv.len() {
        return Err("`--std` needs the directory holding `std.alm`".to_owned());
    }
    let dir = argv.remove(at + 1);
    argv.remove(at);
    if argv.iter().any(|a| a == "--std") {
        return Err("`--std` was given twice".to_owned());
    }
    // Checked here, because `load` falls back to the built-in stub for a `std` it cannot
    // read. The stub has no signatures, so every call into the library is then refused
    // one by one -- "almc0 does not lower a call to `concat` yet" for a path with a typo
    // in it, which names neither the cause nor the fix.
    if !std::path::Path::new(&dir).join("std.alm").is_file() {
        return Err(format!("`--std {dir}` does not hold `std.alm`"));
    }
    Ok(Some(dir))
}

/// Take `-o <file>` out of the argument list, leaving [8.9]'s options behind.
fn take_output(argv: &mut Vec<String>) -> Result<Option<String>, String> {
    let Some(at) = argv.iter().position(|a| a == "-o") else {
        return Ok(None);
    };
    if at + 1 >= argv.len() {
        return Err("`-o` needs a file to write the artifact to".to_owned());
    }
    let path = argv.remove(at + 1);
    argv.remove(at);
    if argv.iter().any(|a| a == "-o") {
        return Err("`-o` was given twice".to_owned());
    }
    Ok(Some(path))
}

fn main() -> ExitCode {
    let mut argv: Vec<String> = std::env::args().skip(1).collect();
    // A driver switch, not one of [8.9]'s: it changes what the compiler prints, not what
    // the program does, so it stays out of the option set that is part of the program's
    // identity (ADR-008).
    let emit_ir = argv.iter().any(|a| a == "--emit-ir");
    argv.retain(|a| a != "--emit-ir");
    // `-o <file>` writes the artifact: the canonical binary IR of §7, which is the form
    // the fixpoint test compares. Also a driver switch — where the bytes are *put* is not
    // part of the program, and ADR-008 forbids the artifact recording a host path at all.
    let out = match take_output(&mut argv) {
        Ok(out) => out,
        Err(e) => {
            eprintln!("almc0: {e}");
            return ExitCode::from(2);
        }
    };
    let std_dir = match take_std(&mut argv) {
        Ok(dir) => dir,
        Err(e) => {
            eprintln!("almc0: {e}");
            return ExitCode::from(2);
        }
    };
    let (options, files) = match Options::parse(&argv) {
        Ok(pair) => pair,
        Err(e) => {
            eprintln!("almc0: {e}");
            return ExitCode::from(2);
        }
    };
    // [4.1]: "The compiler is given the main module", and finds the rest itself.
    let [main] = files.as_slice() else {
        if files.is_empty() {
            eprintln!("almc0: no main module given");
        } else {
            eprintln!(
                "almc0: give one main module, not {}; the compiler finds the modules it \
                 imports itself [4.1]",
                files.len()
            );
        }
        eprintln!("usage: almc0 [options] <MainModule.alm>");
        return ExitCode::from(2);
    };
    let main = std::path::Path::new(main);
    if !main.is_file() {
        eprintln!("almc0: cannot read the main module: it does not exist");
        return ExitCode::from(2);
    }

    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let program = load(
        main,
        &options.path,
        std_dir.as_deref(),
        &mut sources,
        &mut diags,
    );
    // Only resolve if the modules parsed: resolving a tree with holes in it reports
    // names that are missing because the parser could not read them, which buries the
    // real mistake under noise.
    if !diags.has_errors() {
        let symbols = resolve(&program, &mut diags);
        if !diags.has_errors() {
            let consts = evaluate(&program, &mut diags);
            let types = build(&program, &consts, &options, &mut diags);
            if !diags.has_errors() {
                let facts = check(&program, &symbols, &types, &consts, &options, &mut diags);
                if !diags.has_errors()
                    && (emit_ir || out.is_some())
                    && let Some(ir) = lower(
                        &program, &types, &consts, &facts, &sources, &options, &mut diags,
                    )
                {
                    // `alm-core` verifies every IR it loads, and that has to include the
                    // one it has just produced: with no interpreter for an oracle
                    // (ADR-013), a lowering bug found here is a rejected artifact and
                    // found anywhere else is a wrong answer.
                    let faults = alm_core::ir::verify::verify(&ir);
                    if !faults.is_empty() {
                        for f in &faults {
                            eprintln!("almc0: the IR it produced is not valid: {f}");
                        }
                        return ExitCode::from(70);
                    }
                    if emit_ir {
                        print!("{}", alm_core::ir::text(&ir));
                    }
                    if let Some(path) = &out {
                        let bytes = alm_core::ir::binary::write(&ir);
                        if let Err(e) = std::fs::write(path, &bytes) {
                            // The path is in the message because the person typed it;
                            // it is never in the artifact (ADR-008).
                            eprintln!("almc0: cannot write {path}: {e}");
                            return ExitCode::from(74);
                        }
                    }
                }
            }
        }
    }

    let rendered = diags.render(&sources);
    if !rendered.is_empty() {
        eprint!("{rendered}");
    }
    if diags.has_errors() {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}
