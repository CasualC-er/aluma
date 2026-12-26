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
    // `ALM_LLVM_AS` first, so a build pinned to one LLVM version assembles against that
    // version's grammar and not against whatever else is installed. The CI matrix sets
    // it; locally it is unset and the search below finds what there is.
    if let Ok(pinned) = std::env::var("ALM_LLVM_AS") {
        let works = Command::new(&pinned)
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success());
        // Pinned and absent is an error, not a reason to look elsewhere: falling back
        // would assemble against a version nobody asked for and report success, which is
        // exactly the "the pinning broke" case this is here to catch.
        assert!(works, "ALM_LLVM_AS names `{pinned}`, which will not run");
        return Some(PathBuf::from(pinned));
    }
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
    // A directory per call, not per process: the tests in this file run in parallel and
    // a shared one had each removing the other's input underneath it.
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("almbe-emit-{}-{n}", std::process::id()));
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
    // `--std`, as the compiler driver passes it: `std` is imported into every module
    // automatically [4.1], and the Alúma-written part of it lives in `lib/std`.
    let std_dir = repo_root().join("lib/std");
    let loaded = almc0::load::load(
        &dir.join(main),
        &options.path,
        std_dir.to_str(),
        &mut sources,
        &mut diags,
    );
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

/// The body of one emitted function, by mangled name.
fn function<'a>(text: &'a str, mangled: &str) -> &'a str {
    let head = format!("define i32 @\"{mangled}\"(");
    let from = text
        .find(&head)
        .unwrap_or_else(|| panic!("no definition of {mangled}"));
    let rest = &text[from..];
    let to = rest.find("\n}").expect("the end of the function");
    &rest[..to]
}

/// A failure inside a `try` goes to that region's dispatch, not out of the frame.
///
/// `llvm-as` cannot catch this and nor can any count of what emits: the output is
/// perfectly well-formed either way, and the only symptom is that a handler never runs.
/// It was wrong — `here` was read from the block's *entry* stack, and a `try` opens
/// inside a block, so every call in `classify` branched to `unwind` and the program
/// caught nothing at all.
#[test]
fn a_failure_inside_a_try_dispatches_to_its_region() {
    let root = repo_root();
    let dir = root.join("tests/conformance/emit-exceptions");
    let text = emit_case(&dir, "Handlers.alm").unwrap_or_else(|why| panic!("{why}"));

    // `classify` is one `try` around one call, so the call's status branch must name a
    // dispatch block, and nothing in it may leave the frame on a failure.
    let classify = function(&text, "alm.Handlers.classify");
    let after_call = classify
        .split_once("call i32 @\"alm.Handlers.risky\"")
        .expect("the call")
        .1;
    let branch = after_call
        .lines()
        .find(|l| l.trim_start().starts_with("br i1"))
        .expect("a status branch after the call");
    assert!(
        branch.contains(".dispatch"),
        "a call inside a `try` must branch to the region's dispatch, got: {branch}"
    );

    // `nested` is a `try` inside a `try`: the inner dispatch names `Full` and, failing
    // that, chains *outward* rather than out of the frame (abi §6.2).
    let nested = function(&text, "alm.Handlers.nested");
    assert!(
        nested.contains("h1.dispatch:") && nested.contains("h0.dispatch:"),
        "both regions need a dispatch block"
    );
    let inner = nested.split_once("h1.dispatch:").expect("the inner").1;
    assert!(
        inner
            .lines()
            .take_while(|l| !l.contains("h0.dispatch:"))
            .any(|l| l.contains("br label %h0.dispatch")),
        "an unmatched exception goes to the enclosing region, not out of the frame"
    );

    // The outer handler names nothing — [5.2]'s nameless handler — so it catches
    // whatever is in flight and the chain stops: no comparison, and no exit.
    let outer = nested.split_once("h0.dispatch:").expect("the outer").1;
    let outer: Vec<&str> = outer.lines().take_while(|l| !l.ends_with(':')).collect();
    assert!(
        outer.iter().all(|l| !l.contains("icmp")),
        "a nameless handler compares nothing: {outer:?}"
    );

    // `rethrown` catches `Empty` and re-raises with a bare `raise`. That is a branch and
    // nothing else: a fresh `alm_raise` there would replace the report record [5.1]
    // keeps (A-003), so the handler's own block must not call it.
    let rethrown = function(&text, "alm.Handlers.rethrown");
    let handler = rethrown.split_once("h0.dispatch:").expect("the dispatch").1;
    let body = handler
        .split_once("label %L")
        .map(|(_, rest)| rest)
        .unwrap_or(handler);
    assert!(
        !body.contains(&format!("@{}", alm_core::abi::sym::RAISE)),
        "a bare `raise` must not raise again (A-003)"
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

/// abi §8's prohibitions, checked where they can be checked: on the text.
///
/// The `-O0`-vs-`-O2` differential is what *proves* this list matters — it catches a
/// hoisted charge or a sunk store wherever it comes from — but it cannot say which
/// attribute did it, and it only fires once the program in question runs. A forbidden
/// word in the emitted text is a defect whether or not a corpus program happens to
/// expose it, so it is named here as well.
///
/// The words are prohibitions, not a grammar: `nounwind` is required and correct
/// ("nothing unwinds in this design"), and nothing here objects to it.
#[test]
fn nothing_emitted_carries_an_attribute_section_eight_forbids() {
    let root = repo_root();
    let cases = compiling_cases(&root);
    assert!(!cases.is_empty(), "no compiling cases found");
    // `memory(none)` and `memory(read)` are how current LLVM spells `readnone` and
    // `readonly`; both spellings are refused, since `almbe` writes the text by hand and
    // could use either.
    const FORBIDDEN: [&str; 6] = [
        "readnone",
        "readonly",
        "willreturn",
        "speculatable",
        "memory(none)",
        "memory(read)",
    ];
    let mut checked = 0;
    let mut found: Vec<String> = Vec::new();
    for (dir, main) in &cases {
        let Ok(text) = emit_case(dir, main) else {
            continue;
        };
        checked += 1;
        let shown = dir
            .strip_prefix(root.join("tests"))
            .unwrap_or(dir)
            .to_string_lossy()
            .into_owned();
        for (n, line) in text.lines().enumerate() {
            for word in FORBIDDEN {
                if line.contains(word) {
                    found.push(format!("{shown}:{}: `{word}` in `{}`", n + 1, line.trim()));
                }
            }
        }
    }
    assert!(
        found.is_empty(),
        "abi §8 forbids these on anything that can raise, release or yield:\n  {}",
        found.join("\n  ")
    );
    assert!(checked > 0, "nothing was checked at all");
    eprintln!("attributes: {checked} programs carry none of {FORBIDDEN:?}");
}

/// Every `declare` in the emitted module has the arity its call sites use.
///
/// The System V ABI reads the *call site* and nothing else, so a declaration that says four
/// pointers where the call passes three links, runs and gives the right answer — until
/// somebody writes the callee in Rust with the declared signature, reads the first argument,
/// and gets whatever the second register held. `alm.std.send` was declared with four and
/// called with three from the day it was written, and the first entry point to copy the
/// pattern segfaulted on its own handle.
///
/// Checked over the text rather than at the point of emission because that is where the
/// two can disagree: the declaration comes from `library::IN_RUNTIME`'s parameter count and
/// the call site from whichever arm emits the call, and nothing else relates them.
#[test]
fn every_declaration_has_the_arity_its_calls_use() {
    let root = repo_root();
    let cases = compiling_cases(&root);
    assert!(!cases.is_empty(), "no compiling cases found");
    let mut checked = 0;
    let mut wrong: Vec<String> = Vec::new();
    for (dir, main) in &cases {
        let Ok(text) = emit_case(dir, main) else {
            continue;
        };
        checked += 1;
        let shown = dir
            .strip_prefix(root.join("tests"))
            .unwrap_or(dir)
            .to_string_lossy()
            .into_owned();
        // name -> declared parameter count. A variadic declaration would need excluding;
        // `almbe` emits none, and `...` in the list is what would say so.
        let mut declared: std::collections::BTreeMap<String, usize> =
            std::collections::BTreeMap::new();
        for line in text.lines() {
            let Some(rest) = line.strip_prefix("declare ") else {
                continue;
            };
            let Some(open) = rest.find('(') else { continue };
            let Some(close) = rest.rfind(')') else {
                continue;
            };
            let name = rest[..open].rsplit(' ').next().unwrap_or("").to_owned();
            let params = rest[open + 1..close].trim();
            let n = if params.is_empty() {
                0
            } else {
                params.split(',').count()
            };
            declared.insert(name, n);
        }
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            let Some(at) = line.find("call ") else {
                continue;
            };
            let after = &line[at + "call ".len()..];
            let Some(open) = after.find('(') else {
                continue;
            };
            let Some(close) = after.rfind(')') else {
                continue;
            };
            let callee = after[..open]
                .rsplit(' ')
                .next()
                .unwrap_or("")
                .trim_matches('"');
            let Some(want) = declared.get(callee) else {
                continue;
            };
            let argv = after[open + 1..close].trim();
            // A quoted name may hold anything an Alúma name may, and a `share`
            // initializer's is `(initialization of M::N)` [4.2] -- parentheses, spaces and
            // a `::`. So the quoted spans come out before the line is read as a call: what
            // is left is registers, bare globals and types.
            let bare = strip_quoted(argv);
            // Arguments never nest here: `almbe` passes registers and globals, never an
            // inline `getelementptr` or a struct literal. A comma inside one would need
            // real bracket counting, and an argument list that grows one is a reason to
            // revisit this, not to trust it.
            assert!(
                !bare.contains('('),
                "{shown}:{}: a nested argument this counter cannot read: {line}",
                n + 1
            );
            let got = if bare.trim().is_empty() {
                0
            } else {
                bare.split(',').count()
            };
            if got != *want {
                wrong.push(format!(
                    "{shown}:{}: {callee} is declared with {want} parameter(s) and called \
                     with {got}: {line}",
                    n + 1
                ));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "a declaration and its call site disagree:\n  {}",
        wrong.join("\n  ")
    );
    assert!(checked > 0, "nothing was checked at all");
    eprintln!("arity: {checked} programs agree with their own declarations");
}

/// Replace every `"..."` span with a placeholder holding none of its punctuation.
///
/// LLVM quotes a name that is not an identifier, and `almbe` emits several: a `share`
/// initializer's name is `(initialization of Module::Name)` [4.2], and the globals derived
/// from it carry that text. Reading such a line as a call needs the quotes gone first, or
/// the parenthesis inside a *name* looks like a nested argument.
fn strip_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut inside = false;
    for c in s.chars() {
        if c == '"' {
            if !inside {
                out.push('q');
            }
            inside = !inside;
            continue;
        }
        if !inside {
            out.push(c);
        }
    }
    out
}
