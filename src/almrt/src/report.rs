//! The report of [7.5], captured at the raise and written much later (ir §6.3).
//!
//! The order matters and is easy to get wrong. Unwinding **pops frames as it goes**, so
//! by the time anybody asks for the report the frames it describes are gone. The record
//! is therefore taken at the raise, before any frame is popped, and travels with the
//! in-flight exception.

use std::io::Write;

use crate::{Desc, Frame, task};

/// One line of the chain: a procedure and the expression it was evaluating.
struct Entry {
    procedure: String,
    evaluating: String,
}

#[derive(Default)]
pub(crate) struct Record {
    exception: i32,
    task: i64,
    chain: Vec<Entry>,
}

/// The record this task captured at its raise (ADR-017).
///
/// Per task and not program-wide: two tasks can each have an exception in flight, and
/// [8.6] writes "the uncaught-exception report (7.5), with `failed` in place of
/// `uncaught`" for every one of them.
fn held() -> &'static mut Option<Record> {
    &mut crate::state().report
}

/// A C string from the artifact's own data, which is always NUL-terminated and UTF-8:
/// `almbe` wrote it from the source text.
///
/// # Safety
/// `p` is a pointer into the program's read-only data, or null.
pub(crate) unsafe fn cstr(p: *const u8) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0;
    while unsafe { p.add(n).read() } != 0 {
        n += 1;
    }
    String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(p, n) }).into_owned()
}

/// Capture the record for an exception being raised (ir §6.3).
///
/// **The last raise wins, and that is not a weakening of A-003.** A bare re-`raise`
/// keeps the original report record [5.1], and generated code gets that by emitting a
/// branch and no call — nothing reaches here — so a guard here would not be what
/// implements it. What a guard *would* break is the other half of [5.1]: a deferred call
/// that fails while the frame is already unwinding leaves the frame with "the one from
/// the last record that failed, in place of any exception already on its way out", and
/// its report has to name where *that* failure happened.
pub fn capture(exception: i32) {
    let t = task();
    let mut chain = Vec::new();
    let mut frame = t.frames.cast::<Frame>();
    while !frame.is_null() {
        // Sound: the frame list is what `alm_enter` built, and every frame holds the
        // descriptor its own prologue stored (abi §3).
        let desc: *const Desc = unsafe { (*frame).desc };
        let site = unsafe { (*frame).site };
        let (module, name, text) = unsafe {
            let sites = (*desc).sites;
            let text = if sites.is_null() || site < 0 {
                String::new()
            } else {
                cstr(sites.add(site as usize).read())
            };
            (cstr((*desc).module), cstr((*desc).name), text)
        };
        chain.push(Entry {
            procedure: format!("{module}::{name}"),
            evaluating: text,
        });
        frame = unsafe { (*frame).prev };
    }
    *held() = Some(Record {
        exception,
        task: t.number,
        chain,
    });
}

/// The qualified name of a declared exception, from the table `almbe` emitted.
///
/// An id past the end of the table cannot arise from a program this runtime is linked
/// into — the ids and the table come from the same artifact — so the fallback is a
/// statement that something is wrong rather than a name.
#[cfg(not(test))]
fn declared(id: i32) -> String {
    // Checked, not assumed: this is the report path, which runs *because* something has
    // already gone wrong, and `id as usize - len` on an id below the predefined count
    // panics in a debug build and wraps to an enormous index in a release one. A report
    // that cannot name the exception should say so, not fault.
    let Some(index) = (id as usize).checked_sub(alm_core::Predefined::ALL.len()) else {
        return format!("exception #{id}");
    };
    // Sound: both globals are constants of exactly this shape in the linked program
    // (abi §6.1), and the count is what bounds the index.
    let count = unsafe { crate::ALM_EXCEPTION_COUNT } as usize;
    if index >= count {
        return format!("exception #{id}");
    }
    unsafe { cstr(crate::ALM_EXCEPTIONS.as_ptr().add(index).read()) }
}

/// A test binary has no compiled program and so no table (abi §6.1).
#[cfg(test)]
fn declared(id: i32) -> String {
    format!("exception #{id}")
}

/// Write the report [7.5] gives, verbatim in its shape:
///
/// ```text
/// uncaught Overflow in Stats::sum (task 1)
///   evaluating: total + x
///   called from: Stats::average
///   called from: App::start
/// ```
pub fn write() {
    let Some(record) = held().as_ref() else {
        return;
    };
    emit(record, "uncaught", None);
}

/// The same report for a failed *task* [8.6]: "with `failed` in place of `uncaught` and a
/// last line `  parent: task N`".
///
/// Written at step 8 of the boundary, from the thread running the steps, so it takes the
/// record rather than looking it up: the task whose record it is has ended and its own
/// thread is gone or going.
pub(crate) fn write_failure(record: &Record, parent: i64) {
    emit(record, "failed", Some(parent));
}

/// The record one task captured, read from the boundary phase.
///
/// Step 8 writes another task's report, so it cannot go through `held`, which is this
/// thread's.
pub(crate) fn held_by(state: &mut crate::TaskState) -> Option<&Record> {
    state.report.as_ref()
}

/// What goes where the task number goes.
///
/// [7.5] gives `(task N)`, and [4.2] replaces it: "the report gives
/// `(initialization of Module::Name)` in place of the task number". The text itself is the
/// initializer procedure's own name -- lowering gives it that form rather than a qualified
/// one, precisely so that nothing here has to compose it -- and the initializer is the
/// *outermost* frame, so it is the last of the chain and not the first.
///
/// Asked of the record and not of `share::in_initializer`, because the report is written
/// after the initializer has been left: an initializer's frames are what identify it.
fn whose(record: &Record) -> String {
    match record.chain.last() {
        Some(outermost) if outermost.procedure.contains("(initialization of ") => {
            // The frame's name is `Module::(initialization of Module::Name)`: the
            // procedure's qualified form, of a procedure whose own name is already
            // parenthesized. The parentheses printed here are the ones `(task N)` has, so
            // the name's own are stripped rather than nested.
            let at = outermost
                .procedure
                .find("(initialization of ")
                .expect("the match above found it");
            outermost.procedure[at + 1..]
                .trim_end_matches(')')
                .to_owned()
        }
        _ => format!("task {}", record.task),
    }
}

fn emit(record: &Record, lead: &str, parent: Option<i64>) {
    let name = alm_core::Predefined::ALL
        .get(record.exception as usize)
        .map_or_else(
            // A declared exception [4.1], written with its module name while a
            // predefined one is not: the names are in the table `almbe` emitted (abi
            // §6.1), indexed from the first declared id.
            || declared(record.exception),
            |p| p.name().to_owned(),
        );
    let mut out = Vec::new();
    let whose = whose(record);
    match record.chain.first() {
        Some(first) => {
            let _ = writeln!(out, "{lead} {name} in {} ({whose})", first.procedure);
            if !first.evaluating.is_empty() {
                let _ = writeln!(out, "  evaluating: {}", first.evaluating);
            }
            for entry in record.chain.iter().skip(1) {
                let _ = writeln!(out, "  called from: {}", entry.procedure);
            }
        }
        // Raised with no frame live: `alm_enter` failing is the case, since the frame it
        // refused is not on the list.
        None => {
            let _ = writeln!(out, "{lead} {name} ({whose})");
        }
    }
    if let Some(parent) = parent {
        let _ = writeln!(out, "  parent: task {parent}");
    }
    let _ = std::io::stderr().write_all(&out);
    let _ = std::io::stderr().flush();
}
