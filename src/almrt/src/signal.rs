//! Interrupt and terminate signals [8.11], [9.6].
//!
//! "The runtime acts as the parent of the initial task. An interrupt or terminate signal is
//! an outside event, recorded with its round. It is applied at step 7 of the boundary at
//! which it takes effect, as a `cancel` of the initial task. When the program ends because
//! of a signal, its status is 130 or 143. A second signal ends the program at once with the
//! same status, without running any deferred call."
//!
//! So a signal is not handled where it arrives. The handler stores two words and returns;
//! step 7 turns the first of them into a `cancel` of slot 0, and the program then closes by
//! [8.11]'s ordinary procedure -- the same code path a `cancel(h)` from a program takes.
//! That is the whole reason this module is small: the language has one way to end a tree,
//! and a signal is a caller of it.
//!
//! **What a handler may do.** It stores to two atomics and, for a second signal, calls
//! `_exit`. Nothing else is async-signal-safe, and in particular no allocation, no lock and
//! no write through Rust's buffered streams. `_exit` rather than `exit`: the second signal
//! must run nothing, and `exit` runs the C runtime's handlers.

use std::sync::atomic::{AtomicI32, Ordering};

use alm_core::abi;

unsafe extern "C" {
    /// `signal(2)`. The runtime is linked into a C executable by `clang`, so the C library
    /// is already there; declaring the two functions this module needs is cheaper and more
    /// honest than a dependency for them.
    #[cfg(not(test))]
    safe fn signal(signum: i32, handler: usize) -> usize;
    /// `_exit(2)`: ends the process without running an exit handler or flushing a stream.
    fn _exit(code: i32) -> !;
}

/// The signals [8.11] names, with the statuses it gives them: 128 + the number, which is
/// the shell's convention and what "130 or 143" is.
const SIGINT: i32 = 2;
const SIGTERM: i32 = 15;

/// The exit status a signal set, or 0 before any arrives.
///
/// Also the latch that tells a *second* signal from the first: it is written once, by the
/// first handler to win the exchange.
static STATUS: AtomicI32 = AtomicI32::new(0);

/// The signal step 7 has not applied yet, or 0.
///
/// Separate from `STATUS` because the two answer different questions. `STATUS` says a signal
/// arrived and what the program's status is; this says the boundary still owes it a
/// `cancel`. After step 7 takes it, `STATUS` stays set -- it is the exit status -- and a
/// second signal still ends the program at once.
static PENDING: AtomicI32 = AtomicI32::new(0);

/// The handler. Async-signal-safe: two atomic stores, or `_exit`.
///
/// Not compiled under `cfg(test)`, with `install` and the `signal` declaration: its only
/// caller is the operating system, asked for by `install`, whose only caller is `main`, and
/// `main` is not compiled there either. A test binary that installed a handler would also be
/// taking the harness's own interrupt.
#[cfg(not(test))]
extern "C" fn arrived(signum: i32) {
    let status = 128 + signum;
    if STATUS
        .compare_exchange(0, status, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        // "A second signal ends the program at once with the same status, without running
        // any deferred call." The same status is the *first* signal's, which is why it is
        // read back rather than computed from this one's number.
        let first = STATUS.load(Ordering::SeqCst);
        // Sound: `_exit` is async-signal-safe and does not return.
        unsafe { _exit(first) };
    }
    PENDING.store(signum, Ordering::SeqCst);
}

/// Ask for the two signals [8.11] names. Called once, by `main`, before anything runs.
#[cfg(not(test))]
pub(crate) fn install() {
    let handler = arrived as *const () as usize;
    for signum in [SIGINT, SIGTERM] {
        // A failure is `SIG_ERR`, which on Linux means the signal cannot be caught. Neither
        // of these can fail that way, and a program that could not be interrupted is still
        // a program that runs: refusing to start over it would be worse than the thing it
        // cannot do.
        let _ = signal(signum, handler);
    }
}

/// The signal step 7 owes a `cancel` for, taken once.
pub(crate) fn pending() -> Option<i32> {
    match PENDING.swap(0, Ordering::SeqCst) {
        0 => None,
        signum => Some(signum),
    }
}

/// The status a signal set, if one did: "its status is 130 or 143".
pub(crate) fn status() -> Option<i32> {
    match STATUS.load(Ordering::SeqCst) {
        0 => None,
        status => Some(status),
    }
}

/// End the process now, with the signal's status and nothing else run.
///
/// The backstop's answer for the initial task [8.11]. Stopping any other task is a thread
/// that never runs again, but slot 0's thread is the process's own: abandoning it would
/// leave nobody to return a status, and the status is the one thing the signal case has to
/// get right. [5.1] is what makes this an exit and not a return -- "A task that is stopped
/// by the backstop runs none of them" -- so no deferred call, no file closed beyond what the
/// boundary already flushed at step 1, and no report.
pub(crate) fn stop_the_program() -> ! {
    let status = status().unwrap_or(abi::status::RAISED);
    // Sound: `_exit` does not return. Called from the boundary with the gate held, where
    // every other task is parked, so nothing of the program is mid-statement.
    unsafe { _exit(status) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "its status is 130 or 143" -- 128 + the signal number, for the two [8.11] names.
    #[test]
    fn the_two_statuses_are_the_ones_the_section_names() {
        assert_eq!(128 + SIGINT, 130);
        assert_eq!(128 + SIGTERM, 143);
    }
}
