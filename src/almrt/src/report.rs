//! The report of [7.5], captured at the raise and written much later (ir §6.3).
//!
//! The order matters and is easy to get wrong. Unwinding **pops frames as it goes**, so
//! by the time anybody asks for the report the frames it describes are gone. The record
//! is therefore taken at the raise, before any frame is popped, and travels with the
//! in-flight exception.

use std::cell::UnsafeCell;
use std::io::Write;

use crate::{Desc, Frame, task};

/// One line of the chain: a procedure and the expression it was evaluating.
struct Entry {
    procedure: String,
    evaluating: String,
}

#[derive(Default)]
struct Record {
    exception: i32,
    task: i64,
    chain: Vec<Entry>,
}

struct Held(UnsafeCell<Option<Record>>);
unsafe impl Sync for Held {}
static RECORD: Held = Held(UnsafeCell::new(None));

#[allow(clippy::mut_from_ref)]
fn held() -> &'static mut Option<Record> {
    unsafe { &mut *RECORD.0.get() }
}

/// A C string from the artifact's own data, which is always NUL-terminated and UTF-8:
/// `almbe` wrote it from the source text.
///
/// # Safety
/// `p` is a pointer into the program's read-only data, or null.
unsafe fn cstr(p: *const u8) -> String {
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
/// **A bare re-`raise` keeps the original.** [5.1] allows re-raising with a bare
/// `raise`, and amendment A-003 names the original raise point in the report — which is
/// where the fault happened. Generated code gets that for free by emitting a branch and
/// no call, so nothing reaches here; this guard is for a runtime raise during an unwind.
pub fn capture(exception: i32) {
    if held().is_some() {
        return;
    }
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
    let name = alm_core::Predefined::ALL
        .get(record.exception as usize)
        .map_or_else(
            // A declared exception [4.1]. Its name is in the per-module table of ir
            // §6.1, which arrives with the record slice; until then the id says which.
            || format!("exception #{}", record.exception),
            |p| p.name().to_owned(),
        );
    let mut out = Vec::new();
    match record.chain.first() {
        Some(first) => {
            let _ = writeln!(
                out,
                "uncaught {name} in {} (task {})",
                first.procedure, record.task
            );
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
            let _ = writeln!(out, "uncaught {name} (task {})", record.task);
        }
    }
    let _ = std::io::stderr().write_all(&out);
    let _ = std::io::stderr().flush();
}
