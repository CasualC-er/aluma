//! The three rows of [8.4] that no instruction carries, audited against the source.
//!
//! `alm_core::ir::verify` classifies every instruction as charged or free and requires
//! the charge next to the instruction it prices. Three rows escape that, because they
//! are placed by the *shape* of the program rather than by an instruction:
//!
//! - "a simple statement (assignment, call, `return`, `raise`, `defer`) | 1"
//! - "evaluating the condition of `if`, `elsif` or `while` | 1 each time"
//! - "entering a user-defined procedure | 1"
//!
//! Only the AST knows how many of each there were, so this counts them in the parse tree
//! and compares with the charges in the emitted IR, for every corpus program that lowers.
//! A statement that lowers with no charge, or two charges, is a task that yields in the
//! wrong round [8.7] and nothing else would notice.
//!
//! The fourth unplaced row, "unwinding one procedure frame", is the unwinder's and has
//! no emitted charge at all (ADR-006); `almrt` is where it is checked.

use std::path::{Path, PathBuf};

use alm_core::diag::{Diagnostics, SourceMap};
use alm_core::options::Options;
use almc0::ast::{Program, Stmt, StmtKind};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

/// What the step table says a program owes, counted from its source.
#[derive(Default, PartialEq, Eq, Debug)]
struct Expected {
    statements: usize,
    conditions: usize,
    procedures: usize,
}

fn count_program(p: &Program, into: &mut Expected) {
    for decl in &p.decls {
        // A `share`'s initializer is lowered as a procedure with one `return` in it
        // [4.2], and it runs under the step budget like any other, so it is entered
        // once and its one statement is charged once.
        if matches!(decl.kind, almc0::ast::DeclKind::Share { .. }) {
            into.procedures += 1;
            into.statements += 1;
        }
        if let almc0::ast::DeclKind::Proc { body, .. } = &decl.kind {
            // "entering a user-defined procedure | 1" — one per procedure *body*. A
            // declaration without one is a forward declaration in an `also` group [4.3].
            into.procedures += 1;
            count_body(&body.body, into);
        }
    }
}

fn count_body(body: &[Stmt], into: &mut Expected) {
    for s in body {
        match &s.kind {
            // "a simple statement (assignment, call, `return`, `raise`, `defer`)". The
            // reference lists five; `exit` and `next` are in none of the rows, and are
            // branches rather than statements that do work.
            StmtKind::Assign { .. }
            | StmtKind::Call { .. }
            | StmtKind::Return(_)
            | StmtKind::Raise(_)
            | StmtKind::Defer { .. } => into.statements += 1,
            StmtKind::Exit | StmtKind::Next => {}
            StmtKind::If { arms, otherwise } => {
                // "the condition of `if`, `elsif` or `while` | 1 each time": one per arm,
                // since an `elsif` is an arm. The `else` has no condition.
                into.conditions += arms.len();
                for (_, b) in arms {
                    count_body(b, into);
                }
                if let Some(b) = otherwise {
                    count_body(b, into);
                }
            }
            StmtKind::While { body, .. } => {
                into.conditions += 1;
                count_body(body, into);
            }
            StmtKind::Try { body, handlers } => {
                // A `try` is not in any row: it opens a region and does no work. Its
                // handlers' bodies are ordinary statements.
                count_body(body, into);
                for h in handlers {
                    count_body(&h.body, into);
                }
            }
        }
    }
}

/// What the emitted IR charges, counted from the textual form.
fn count_charges(ir: &str) -> Expected {
    let mut out = Expected::default();
    for line in ir.lines().map(str::trim) {
        match line {
            "charge 1 stmt" => out.statements += 1,
            "charge 1 cond" => out.conditions += 1,
            "charge 1 entry" => out.procedures += 1,
            _ => {}
        }
    }
    out
}

fn field(text: &str, name: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == name).then(|| v.trim().to_owned())
    })
}

#[test]
fn the_statement_condition_and_entry_charges_match_the_source() {
    let root = repo_root();
    let compiler = PathBuf::from(env!("CARGO_BIN_EXE_almc0"));
    let mut audited = 0;
    let mut wrong: Vec<String> = Vec::new();

    let mut stack = vec![root.join("tests")];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).expect("readable").flatten() {
            if e.path().is_dir() {
                stack.push(e.path());
            }
        }
        let Ok(manifest) = std::fs::read_to_string(dir.join("test.manifest")) else {
            continue;
        };
        if !matches!(
            field(&manifest, "mode").as_deref(),
            Some("compile-ok") | Some("run")
        ) {
            continue;
        }
        let Some(main) = field(&manifest, "main") else {
            continue;
        };

        let out = std::process::Command::new(&compiler)
            .arg("--emit-ir")
            .arg("--path")
            .arg(&dir)
            .arg(dir.join(&main))
            .output()
            .expect("the compiler runs");
        let ir = String::from_utf8_lossy(&out.stdout);
        // A program the rest of Phase 3 has not reached yet emits no IR; the lowering
        // gate is what tracks those, and auditing half a program would be meaningless.
        if ir.trim().is_empty() {
            continue;
        }

        // Parse the same program again and count what the table says it owes.
        let mut sources = SourceMap::new();
        let mut diags = Diagnostics::default();
        let loaded = almc0::load::load(
            &dir.join(&main),
            &[dir.display().to_string()],
            None,
            &mut sources,
            &mut diags,
        );
        // A generic module is emitted once per instance and not at all as itself [4.4],
        // so its statements are owed once per copy. The type graph is what knows how many
        // there are, and counting the source once was wrong in both directions: too few
        // charges for two instances, and too many for a generic module nobody imports.
        let consts = almc0::consts::evaluate(&loaded, &mut diags);
        let types = almc0::types::build(&loaded, &consts, &Options::default(), &mut diags);
        let mut expected = Expected::default();
        for m in &loaded.modules {
            let Some(program) = &m.program else { continue };
            let copies = if program.generics.is_empty() {
                1
            } else {
                (0..types.instances.len())
                    .filter(|n| types.instances.get(*n).is_some_and(|e| e.generic == m.name))
                    .count()
            };
            let mut one = Expected::default();
            count_program(program, &mut one);
            expected.statements += one.statements * copies;
            expected.conditions += one.conditions * copies;
            expected.procedures += one.procedures * copies;
        }

        let found = count_charges(&ir);
        let name = dir
            .strip_prefix(&root)
            .unwrap_or(&dir)
            .display()
            .to_string();
        if found != expected {
            wrong.push(format!(
                "{name}: source says {expected:?}, IR charges {found:?}"
            ));
        }
        audited += 1;
    }

    assert!(audited > 0, "nothing was audited");
    println!("charges: {audited} programs audited against the step table");
    assert!(
        wrong.is_empty(),
        "{} of {audited} programs charge the step table wrongly:\n\n{}",
        wrong.len(),
        wrong.join("\n")
    );

    // `Options` is in scope so the audit can be re-run under a different `--max-digits`
    // or `--path` without the counts moving: the charges are a function of the source.
    let _ = Options::default();
}
