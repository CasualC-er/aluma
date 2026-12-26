//! Deliberate perturbation of the thread interleaving, for the determinism property test.
//!
//! [8.3] runs the tasks of a round on real threads in an unspecified order, and every
//! ordering a program can observe is fixed at the boundary instead: output in task-number
//! order (step 1), messages by sender number then send order (step 5), versions at step 6,
//! numbers at step 4. So the same program must give the same answer however the threads
//! happened to interleave -- which is a property, and a property is only tested by trying to
//! break it.
//!
//! Running a program twice does not try. The interleaving a machine produces is stable
//! enough that two runs usually take the same path through the race, so a corpus that passed
//! that way would be saying the machine is deterministic rather than that the language is.
//! `ALM_JITTER=<seed>` makes the runtime yield and occasionally sleep at the points where
//! two tasks can race for an ordering, which moves the race's outcome around between runs.
//!
//! **It changes no semantics.** Every call is a `yield_now` or a short `sleep`, at a point
//! where the task is about to do something the boundary orders anyway. An environment
//! variable and not a compiler option on purpose: [8.4] makes the options "part of the
//! program's identity", and this must not be part of anything's identity -- a program built
//! once answers the same with the variable set and unset, and that is the whole claim.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

/// The jitter seed, or 0 for "no jitter". Read once, by `install`.
static SEED: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// This thread's jitter stream. Separate from the task's `random` stream [9.6], which
    /// it must not move: a program whose draws depended on the jitter would make the
    /// property test fail for the one reason that is not a bug.
    static STREAM: Cell<u64> = const { Cell::new(0) };
}

/// Read `ALM_JITTER`. Called once, by `main`, which is not compiled under `cfg(test)`.
///
/// `std::env::var` and not `std::env::args`: the environment is the C library's `environ`,
/// which is there whatever ran at start-up, while Rust's argument vector is captured by an
/// initializer a staticlib may not get (which is why `main` keeps `argc` and `argv` itself).
#[cfg(not(test))]
pub(crate) fn install() {
    let Ok(text) = std::env::var("ALM_JITTER") else {
        return;
    };
    let Ok(seed) = text.trim().parse::<u64>() else {
        return;
    };
    // 0 is "off", so a caller asking for seed 0 gets the next one up rather than silently
    // getting no jitter at all.
    SEED.store(seed.max(1), Ordering::Relaxed);
}

/// Is jitter on? One relaxed load, so a call on a path that runs often costs nothing when
/// it is off -- which is every run but the property test's.
fn on() -> bool {
    SEED.load(Ordering::Relaxed) != 0
}

/// Advance one stream, SplitMix64 as ADR-012 writes it.
///
/// The same generator as `random`, because there is no reason for a second one; a stream of
/// its own, because this one must not be observable.
///
/// The state and the seed are arguments rather than the thread-local and the static, so that
/// a test can drive the generator without writing `SEED` -- a test that wrote it would be
/// turning jitter on for every other test in the process, which run on threads beside it.
fn advance(state: &mut u64, seed: u64) -> u64 {
    if *state == 0 {
        // Seeded from the jitter seed and this thread, so that two threads perturb
        // differently and one seed reproduces a whole run's pattern as far as the
        // operating system lets it.
        let thread = format!("{:?}", std::thread::current().id());
        let mut mixed = seed;
        for b in thread.bytes() {
            mixed = mixed
                .wrapping_add(u64::from(b))
                .wrapping_mul(0x9E37_79B9_7F4A_7C15);
        }
        *state = mixed | 1;
    }
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Advance this thread's stream.
fn draw() -> u64 {
    STREAM.with(|s| {
        let mut state = s.get();
        let drawn = advance(&mut state, SEED.load(Ordering::Relaxed));
        s.set(state);
        drawn
    })
}

/// Perturb the interleaving here, if jitter is on.
///
/// Called at the points where two tasks can race for an ordering the language fixes
/// elsewhere: arriving at the gate, sending, answering, publishing, spawning, and the first
/// instruction of a task body. Mostly a yield, because a yield is what reorders threads;
/// occasionally a short sleep, because a yield alone cannot make one thread *late*, and
/// being late is how a task misses a round it would otherwise have made.
pub(crate) fn perturb() {
    if !on() {
        return;
    }
    match draw() % 8 {
        0 => std::thread::sleep(std::time::Duration::from_millis(1)),
        1..=4 => std::thread::yield_now(),
        // The rest do nothing, so that a point is sometimes not perturbed at all: a jitter
        // that always fired would be one fixed alternative schedule rather than many.
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Off by default, and a call costs one load and a return.
    #[test]
    fn nothing_happens_without_the_variable() {
        assert!(!on());
        perturb();
    }

    /// The stream is this module's, and drawing from it moves nothing a program can see.
    /// Checked the only way a unit test can: two draws differ, and the seed is what starts
    /// them. Driven through `advance` with a state of its own, because `SEED` is shared with
    /// every other test in the process and `on()` reads it.
    #[test]
    fn the_stream_is_its_own() {
        let mut state = 0;
        let first = advance(&mut state, 7);
        let second = advance(&mut state, 7);
        assert_ne!(first, second);

        // A different seed starts a different stream.
        let mut other = 0;
        assert_ne!(first, advance(&mut other, 11));
    }
}
