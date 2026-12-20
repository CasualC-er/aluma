//! Running a test against a compiler.
//!
//! The harness invokes the compiler as a subprocess rather than linking it, for two
//! reasons: the thing under test is the whole toolchain including its exit status
//! [9.1], and from Phase 3b onward the pipeline is several processes anyway (`almc0`,
//! `almbe`, `clang`). A test that passes here is a test that would pass for a user.
//!
//! ## What is checked, per mode
//!
//! | Mode | Checked |
//! |---|---|
//! | `compile-ok` | the compiler exits 0 and reports nothing |
//! | `compile-error` | the compiler exits 1, and the lines carrying an error are exactly the annotated ones (or the `[diagnostics]` section matches exactly) |
//! | `run` | `Pending` until there is a backend to produce a binary (Phase 3b) |
//!
//! Exit status 2 from the compiler is always a failure, whatever the mode: it means the
//! harness invoked it wrongly, which is a broken test rather than a rejected program
//! (see `almc0`'s `main`).

use std::path::Path;
use std::process::Command;

use crate::manifest::{Expect, Manifest, Mode, Severity};

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Outcome {
    Pass,
    Fail(String),
    /// The toolchain cannot run this test yet.
    Pending(&'static str),
}

#[derive(Clone, Debug)]
pub struct Report {
    pub name: String,
    pub outcome: Outcome,
}

/// One diagnostic as the harness reads it back: a primary line only.
///
/// Notes are indented by two spaces and are *not* diagnostics in their own right —
/// counting them would make a cycle error look like three mistakes and break the "one
/// annotation per line" rule.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Reported {
    pub module: String,
    pub line: u32,
    pub severity: Severity,
    pub message: String,
}

/// Parse what the compiler wrote to standard error.
///
/// The format is `module:line:column: error: message` or `... warning: message`, with
/// notes indented. This is the one place the harness depends on the diagnostic format,
/// which is why `alm_core::diag` documents it as an interface rather than a convenience.
///
/// Warnings are read back as well as errors. A harness that read only errors would make
/// every warning invisible to the corpus, which is worse than not having warnings: a
/// rule demoted from error to warning would keep passing its negative test while
/// silently no longer rejecting anything.
pub fn parse_diagnostics(stderr: &str) -> Vec<Reported> {
    let mut out = Vec::new();
    for raw in stderr.lines() {
        // An indented line is a note belonging to the diagnostic above it.
        if raw.starts_with(' ') || raw.is_empty() {
            continue;
        }
        let mut parts = raw.splitn(4, ':');
        let (Some(module), Some(line), Some(_col), Some(rest)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let Ok(line) = line.trim().parse::<u32>() else {
            continue;
        };
        let rest = rest.trim_start();
        let (severity, message) = if let Some(m) = rest.strip_prefix("error: ") {
            (Severity::Error, m)
        } else if let Some(m) = rest.strip_prefix("warning: ") {
            (Severity::Warning, m)
        } else {
            continue;
        };
        out.push(Reported {
            module: module.to_owned(),
            line,
            severity,
            message: message.to_owned(),
        });
    }
    out
}

/// Run one test with the given compiler binary.
pub fn run(m: &Manifest, compiler: &Path) -> Report {
    let outcome = match m.mode {
        Mode::Run => Outcome::Pending("no backend yet (Phase 3b)"),
        Mode::CompileOk => compile_ok(m, compiler),
        Mode::CompileError => compile_error(m, compiler),
    };
    Report {
        name: m.name.clone(),
        outcome,
    }
}

/// Invoke the compiler on the test's main module.
///
/// Only the main module is named: [4.1] says the compiler is given the main module and
/// finds the rest itself, through the `--path` that `compile_options` adds. So a
/// multi-module test exercises the module loader, which is the point — passing every
/// file would bypass exactly the thing under test.
fn invoke(m: &Manifest, compiler: &Path) -> Result<(i32, String), String> {
    let output = Command::new(compiler)
        .args(m.compile_options())
        .arg(m.main_path())
        .output()
        .map_err(|e| format!("cannot run {}: {e}", compiler.display()))?;
    let status = output.status.code().unwrap_or(-1);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    Ok((status, stderr))
}

fn compile_ok(m: &Manifest, compiler: &Path) -> Outcome {
    let (status, stderr) = match invoke(m, compiler) {
        Ok(pair) => pair,
        Err(e) => return Outcome::Fail(e),
    };
    match status {
        // A `compile-ok` test may carry warnings, because a warning does not reject the
        // program. It may not carry *unannotated* ones: `check_annotations` holds the
        // reported set to exactly the annotated set, so a new warning firing on the doc
        // corpus is a failure and not a silent change of behaviour.
        0 => {
            let problems = check_annotations(&m.expected, &parse_diagnostics(&stderr));
            if problems.is_empty() {
                Outcome::Pass
            } else {
                Outcome::Fail(problems.join("\n"))
            }
        }
        2 => Outcome::Fail(format!("the compiler was invoked wrongly:\n{stderr}")),
        _ => Outcome::Fail(format!("expected this to compile, but:\n{stderr}")),
    }
}

fn compile_error(m: &Manifest, compiler: &Path) -> Outcome {
    let (status, stderr) = match invoke(m, compiler) {
        Ok(pair) => pair,
        Err(e) => return Outcome::Fail(e),
    };
    if status == 2 {
        return Outcome::Fail(format!("the compiler was invoked wrongly:\n{stderr}"));
    }
    if status == 0 {
        return Outcome::Fail("expected this to be rejected, but it compiled".to_owned());
    }

    // An explicit `[diagnostics]` section is matched whole, which is how a test pins
    // the exact wording of a message.
    if matches!(m.diagnostics, Expect::Exact(_) | Expect::Verbatim(_))
        && !m.diagnostics.matches(&stderr)
    {
        return Outcome::Fail(format!(
            "diagnostics do not match.\nexpected:\n{}\nactual:\n{stderr}",
            m.diagnostics.text().unwrap_or("")
        ));
    }

    if m.expected.is_empty() {
        return Outcome::Pass;
    }

    let problems = check_annotations(&m.expected, &parse_diagnostics(&stderr));
    if problems.is_empty() {
        Outcome::Pass
    } else {
        Outcome::Fail(problems.join("\n"))
    }
}

/// Compare the annotated lines with the diagnostics the compiler reported.
///
/// The set of (line, severity) pairs must be **exactly** the annotated set: a missing
/// diagnostic and an unannotated one are both failures, so neither a rule that was never
/// implemented nor a diagnostic that fires on the wrong line can pass by accident.
///
/// Severity is matched, not ignored. An `#!error` is not satisfied by a warning on that
/// line, and a `#!warning` is not satisfied by an error: those are the two ways a rule
/// silently changes strength, and distinguishing them is the whole reason the harness
/// reads warnings at all.
///
/// A pure function, deliberately: it is the part of the harness most worth testing, and
/// a harness whose own comparison is untested is a harness that always passes.
/// `an` before `error`, `a` before `warning`. Trivial, and worth it: these strings are
/// what a failing test prints, and the corpus is read far more often than it is written.
fn article(severity: Severity) -> &'static str {
    match severity {
        Severity::Error => "an",
        Severity::Warning => "a",
    }
}

pub fn check_annotations(
    expected: &[crate::manifest::Expected],
    reported: &[Reported],
) -> Vec<String> {
    let mut problems = Vec::new();
    for want in expected {
        // A manifest annotation names the file (`M.alm`); a diagnostic names the
        // module (`M`). See `alm_core::diag` for why.
        let module = want.module.trim_end_matches(".alm");
        let here: Vec<&Reported> = reported
            .iter()
            .filter(|r| r.module == module && r.line == want.line)
            .collect();
        let found: Vec<&&Reported> = here
            .iter()
            .filter(|r| r.severity == want.severity)
            .collect();
        if found.is_empty() {
            // Naming what *was* reported here turns the commonest failure — a rule that
            // changed strength — from a puzzle into a sentence.
            let instead = match here.as_slice() {
                [] => String::new(),
                other => format!(
                    "; reported here: {:?}",
                    other
                        .iter()
                        .map(|r| format!("{}: {}", r.severity, r.message))
                        .collect::<Vec<_>>()
                ),
            };
            problems.push(format!(
                "{module}:{}: expected {} {} here, none{instead}",
                want.line,
                article(want.severity),
                want.severity
            ));
            continue;
        }
        if let Some(text) = &want.contains
            && !found.iter().any(|r| r.message.contains(text))
        {
            problems.push(format!(
                "{module}:{}: no {} mentions {text:?}; got {:?}",
                want.line,
                want.severity,
                found.iter().map(|r| &r.message).collect::<Vec<_>>()
            ));
        }
    }
    for got in reported {
        let annotated = expected.iter().any(|w| {
            w.module.trim_end_matches(".alm") == got.module
                && w.line == got.line
                && w.severity == got.severity
        });
        if !annotated {
            problems.push(format!(
                "{}:{}: unexpected {}: {}",
                got.module, got.line, got.severity, got.message
            ));
        }
    }
    problems
}

/// Run a whole set of tests and summarise.
#[derive(Clone, Default, Debug)]
pub struct Summary {
    pub passed: usize,
    pub pending: usize,
    pub failures: Vec<(String, String)>,
}

impl Summary {
    pub fn add(&mut self, dir: &Path, report: Report) {
        match report.outcome {
            Outcome::Pass => self.passed += 1,
            Outcome::Pending(_) => self.pending += 1,
            Outcome::Fail(why) => self.failures.push((dir.display().to_string(), why)),
        }
    }

    pub fn total(&self) -> usize {
        self.passed + self.pending + self.failures.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_note_is_not_counted_as_an_error() {
        // [4.3]'s cycle error is one diagnostic with two notes. Counting the notes
        // would make it look like three mistakes on three lines.
        let stderr = "App:1:1: error: these types contain each other by value\n  \
                      App:1:6: note: `Node` contains `Tree`\n  \
                      Tree:1:6: note: `Tree` contains `Node`\n";
        let got = parse_diagnostics(stderr);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].module, "App");
        assert_eq!(got[0].line, 1);
        assert_eq!(got[0].message, "these types contain each other by value");
    }

    #[test]
    fn several_diagnostics_are_read_in_order() {
        let stderr = "A:3:1: error: first\nB:9:4: error: second\n";
        let got = parse_diagnostics(stderr);
        assert_eq!(got.len(), 2);
        assert_eq!((got[0].line, got[1].line), (3, 9));
        assert_eq!(got[1].module, "B");
    }

    #[test]
    fn a_warning_is_read_back_as_a_warning() {
        // Both are read, and the severity is kept. The harness used to drop warnings
        // entirely, which made a rule demoted from error to warning invisible to the
        // corpus (`QUESTIONS.md` §7).
        let got = parse_diagnostics("A:1:1: warning: careful\nA:2:1: error: no\n");
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].severity, Severity::Warning);
        assert_eq!(got[1].severity, Severity::Error);
    }

    #[test]
    fn severity_is_matched_not_ignored() {
        // An `#!error` is not satisfied by a warning on that line — and the message says
        // what was reported instead, because this is what a demoted rule looks like.
        let expected = [want("M.alm", 4, Some("rounds 2 times"))];
        let demoted = check_annotations(&expected, &[got_warning("M", 4, "rounds 2 times")]);
        assert_eq!(demoted.len(), 2, "{demoted:?}");
        assert!(
            demoted
                .iter()
                .any(|p| p.contains("expected an error here, none")
                    && p.contains("warning: rounds 2 times")),
            "{demoted:?}"
        );
        assert!(
            demoted.iter().any(|p| p.contains("unexpected warning")),
            "{demoted:?}"
        );

        // And the reverse: a `#!warning` is not satisfied by an error. A rule promoted
        // to an error has changed what programs compile, so the corpus must notice.
        let expected = [want_warning("M.alm", 4, None)];
        let promoted = check_annotations(&expected, &[got("M", 4, "rounds 2 times")]);
        assert_eq!(promoted.len(), 2, "{promoted:?}");
        assert!(
            promoted
                .iter()
                .any(|p| p.contains("expected a warning here, none")),
            "{promoted:?}"
        );

        // The matching case passes.
        assert!(check_annotations(&expected, &[got_warning("M", 4, "rounds 2 times")]).is_empty());
    }

    #[test]
    fn a_message_containing_a_colon_survives() {
        // The message is everything after the fourth field, so colons in it are safe.
        let got = parse_diagnostics("A:1:1: error: expected `;`, found `:`\n");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].message, "expected `;`, found `:`");
    }

    fn want(module: &str, line: u32, contains: Option<&str>) -> crate::manifest::Expected {
        crate::manifest::Expected {
            module: module.to_owned(),
            line,
            severity: Severity::Error,
            contains: contains.map(str::to_owned),
        }
    }

    fn want_warning(module: &str, line: u32, contains: Option<&str>) -> crate::manifest::Expected {
        crate::manifest::Expected {
            severity: Severity::Warning,
            ..want(module, line, contains)
        }
    }

    fn got(module: &str, line: u32, message: &str) -> Reported {
        Reported {
            module: module.to_owned(),
            line,
            severity: Severity::Error,
            message: message.to_owned(),
        }
    }

    fn got_warning(module: &str, line: u32, message: &str) -> Reported {
        Reported {
            severity: Severity::Warning,
            ..got(module, line, message)
        }
    }

    #[test]
    fn annotations_and_errors_must_match_exactly() {
        let expected = [want("M.alm", 6, Some("do not chain"))];

        // The happy case.
        assert!(
            check_annotations(&expected, &[got("M", 6, "comparisons do not chain")]).is_empty()
        );

        // A rule that was never implemented: the annotation is there, the error is not.
        let missing = check_annotations(&expected, &[]);
        assert_eq!(missing.len(), 1);
        assert!(
            missing[0].contains("expected an error here, none"),
            "{missing:?}"
        );

        // A diagnostic that fires on the wrong line fails twice over, which is right:
        // the annotated line has no error, and line 7 has one nobody asked for.
        let wrong_line = check_annotations(&expected, &[got("M", 7, "comparisons do not chain")]);
        assert_eq!(wrong_line.len(), 2, "{wrong_line:?}");
        assert!(
            wrong_line.iter().any(|p| p.contains("unexpected error")),
            "{wrong_line:?}"
        );

        // The right line, the wrong message.
        let wrong_text = check_annotations(&expected, &[got("M", 6, "expected `;`")]);
        assert_eq!(wrong_text.len(), 1);
        assert!(
            wrong_text[0].contains("no error mentions"),
            "{wrong_text:?}"
        );

        // An error in another module is not this annotation's.
        let other = check_annotations(&expected, &[got("Other", 6, "comparisons do not chain")]);
        assert_eq!(other.len(), 2, "{other:?}");
    }

    #[test]
    fn an_annotation_without_text_accepts_any_message_on_that_line() {
        let expected = [want("M.alm", 3, None)];
        assert!(check_annotations(&expected, &[got("M", 3, "anything at all")]).is_empty());
        assert!(!check_annotations(&expected, &[got("M", 4, "anything at all")]).is_empty());
    }

    #[test]
    fn two_errors_on_one_annotated_line_are_allowed() {
        // One mistake may legitimately produce a primary error and a second on the same
        // line; the rule is about the set of *lines*, not the count.
        let expected = [want("M.alm", 2, Some("first"))];
        let reported = [got("M", 2, "first thing"), got("M", 2, "second thing")];
        assert!(check_annotations(&expected, &reported).is_empty());
    }

    #[test]
    fn noise_is_ignored_rather_than_misread() {
        // A line the compiler wrote that is not a diagnostic — a panic message, say —
        // must not be read as an error at line 0 of a module called "thread".
        let got = parse_diagnostics("thread 'main' panicked at src/x.rs:1:1:\nboom\n");
        assert!(got.is_empty(), "{got:?}");
    }
}
