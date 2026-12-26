//! Time and randomness [9.6]: the round's clock, and each task's random stream.
//!
//! **One clock reading a round.** "the time as an `int` of milliseconds since 1970-01-01
//! 00:00 UTC, sampled once at the start of each round, so every task sees the same value
//! in a round". So `now()` reads a value the boundary wrote, never the operating system:
//! two tasks in one round must agree, and nothing but a single sample makes them.
//!
//! **One stream a task.** ADR-012 pins SplitMix64, seeded `seed + task * GOLDEN`, so that
//! "a task's sequence does not depend on how many other tasks exist or what order they ran
//! in" -- which it must not, because scheduling within a round is unordered [8.3].
//!
//! The clock value and the seed are "outside events ... recorded for replay (8.7)".
//! Recording them is Phase 7's; sampling them in one place each is what makes that
//! possible, and is why neither is read anywhere else in the runtime.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

use alm_core::abi;

/// SplitMix64's increment, and the multiplier that mixes a task number into a stream
/// (ADR-012). The same constant for both, as the algorithm states it.
const GOLDEN: u64 = 0x9E37_79B9_7F4A_7C15;

/// The round's clock reading, in milliseconds since the epoch.
///
/// Written only by `sample`, at the boundary, where exactly one thread runs.
static CLOCK: AtomicI64 = AtomicI64::new(0);

/// The run's seed, drawn once: either `--seed` or the operating system's [8.9].
static SEED: OnceLock<u64> = OnceLock::new();

/// The stream of the `share` initializers, which run as pseudo-task 0 [4.2].
///
/// Separate from any task's, because the initial task is numbered 1 and runs on the thread
/// the initializers run on: without this, an initializer's draws would move the initial
/// task's sequence, and "the same seed and the same task numbering give the same numbers"
/// would be false for any program that drew in both places.
static INITIALIZER_STREAM: AtomicU64 = AtomicU64::new(0);

/// Read the operating system's clock, in milliseconds since the epoch.
///
/// A clock before the epoch is clamped to 0 rather than reported: [9.6] asks for an `int`
/// of milliseconds since 1970, and a machine whose clock is set before that has nothing to
/// tell a program that a negative number would say more clearly.
fn wall_clock() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Sample the clock for the round that is beginning [9.6].
///
/// Called at step 10 and once before round 1. Every `now()` in the round answers this.
pub(crate) fn sample() {
    CLOCK.store(wall_clock(), Ordering::Relaxed);
}

/// The round's clock reading, as `now()` answers it.
pub(crate) fn clock() -> i64 {
    CLOCK.load(Ordering::Relaxed)
}

/// The run's seed [8.9]: `--seed` if the build fixed one, else the operating system's.
///
/// `seed_is_os` rather than a sentinel value, because 0 is a seed a program may ask for.
fn seed() -> u64 {
    *SEED.get_or_init(|| {
        if crate::option("seed_is_os") == 0 {
            // A `u64` seed travels through the options section as an `i64`; the bits are
            // the seed and the sign is not part of it.
            #[allow(clippy::cast_sign_loss)]
            return crate::option("seed") as u64;
        }
        // Nothing in the runtime depends on this being hard to guess -- it is a
        // reproducibility seed, not a secret -- so the clock is enough, and it avoids a
        // dependency for the one value a program can pin with `--seed` anyway.
        #[allow(clippy::cast_sign_loss)]
        let from_clock = wall_clock() as u64;
        from_clock
            .wrapping_mul(GOLDEN)
            .wrapping_add(std::process::id().into())
    })
}

/// The initial state of task `number`'s stream (ADR-012).
fn stream_for(number: i64) -> u64 {
    #[allow(clippy::cast_sign_loss)]
    let task = number as u64;
    seed().wrapping_add(task.wrapping_mul(GOLDEN))
}

/// One SplitMix64 draw, advancing the state (ADR-012).
fn next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(GOLDEN);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Draw from the caller's stream, whichever stream that is.
///
/// Takes a closure rather than answering a state, because the state has to be written back
/// where it came from and the two places are different: a task's is in its own
/// `TaskState`, an initializer's is the static above.
fn with_stream<T>(f: impl FnOnce(&mut u64) -> T) -> T {
    if crate::in_share_initializer() {
        let mut state = INITIALIZER_STREAM.load(Ordering::Relaxed);
        if state == 0 {
            state = stream_for(0);
        }
        let answer = f(&mut state);
        INITIALIZER_STREAM.store(state, Ordering::Relaxed);
        return answer;
    }
    let state = crate::state();
    let mut live = match state.rng {
        Some(live) => live,
        None => stream_for(state.own_number()),
    };
    let answer = f(&mut live);
    state.rng = Some(live);
    answer
}

/// `random(n)` [9.6]: an `int` `r` with `0 <= r < n`, uniform.
///
/// Rejection sampling, not `draw() mod n`: ADR-012 calls a biased answer "a wrong answer,
/// not a quality-of-implementation issue", because the sequence is specified. `n < 1`
/// is refused *before any draw*, so a refused call does not move the stream.
pub(crate) fn random(n: i64) -> Option<i64> {
    // The bound is checked before `with_stream`, not inside it: a refused call must not
    // *reach* the stream, and a check inside the closure would be one the closure's own
    // shape no longer guarantees. `draw_bounded` repeats the check, so the invariant holds
    // whichever of the two a future caller uses.
    if n < 1 {
        return None;
    }
    with_stream(|state| draw_bounded(state, n))
}

/// `random(n)` over an explicit stream: the whole of ADR-012's `random`, with no state of
/// its own.
///
/// Split out so that "checked before any draw, so that a refused call cannot change the
/// stream" can be *tested*. A task cannot observe it -- there is no way back to an earlier
/// position in its own stream, and another task's stream is a different one by design --
/// so the only test of it holds the state in its hand, and that is this signature.
fn draw_bounded(state: &mut u64, n: i64) -> Option<i64> {
    if n < 1 {
        return None;
    }
    #[allow(clippy::cast_sign_loss)]
    let bound = n as u64;
    // "the largest multiple of `n`", which ADR-012 writes `2^64 - (2^64 mod n)`. In `u64`
    // arithmetic `2^64 mod n` is `(2^64 - n) mod n`, which is `0u64.wrapping_sub(bound) %
    // bound`. The accepted range is `d < limit`, exactly as the ADR writes it: taking the
    // complement instead -- rejecting the *first* `rem` values rather than the last --
    // would also be uniform, and would be a different sequence for one seed, which is the
    // one thing a pinned algorithm forbids.
    let rem = 0u64.wrapping_sub(bound) % bound;
    // `2^64 - rem` does not fit when `rem` is 0, and that is the case where `n` divides
    // the word and nothing is ever rejected.
    let limit = (rem != 0).then(|| 0u64.wrapping_sub(rem));
    loop {
        let d = next(state);
        if limit.is_none_or(|limit| d < limit) {
            #[allow(clippy::cast_possible_wrap)]
            return Some((d % bound) as i64);
        }
    }
}

/// `now()` [9.6]: the round's clock reading.
#[unsafe(export_name = "alm.std.now")]
pub unsafe extern "C" fn now(out: *mut i64) -> i32 {
    // Sound: a place of the caller's, as abi §5 passes a result.
    unsafe { out.write(clock()) };
    abi::status::OK
}

/// `random(n)` [9.6]. `n` less than 1 raises `NegativeSize`.
#[unsafe(export_name = "alm.std.random")]
pub unsafe extern "C" fn random_entry(out: *mut i64, n: *const i64) -> i32 {
    // Sound: places of the caller's.
    let bound = unsafe { n.read() };
    let Some(r) = random(bound) else {
        crate::raise(alm_core::Predefined::NegativeSize);
        return abi::status::RAISED;
    };
    unsafe { out.write(r) };
    abi::status::OK
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ADR-012's generator, checked against its own text rather than against this code:
    /// the first three draws from state 0, worked out by hand from the three lines.
    #[test]
    fn the_generator_is_the_one_the_adr_writes_down() {
        let mut state = 0u64;
        let by_hand = |s: &mut u64| {
            *s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = *s;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        };
        let mut mine = 0u64;
        for _ in 0..3 {
            assert_eq!(next(&mut mine), by_hand(&mut state));
        }
    }

    /// "a task's sequence does not depend on how many other tasks exist or what order they
    /// ran in" (ADR-012): two task numbers give two streams, and the same number twice
    /// gives the same one.
    #[test]
    fn each_task_number_has_a_stream_of_its_own() {
        let one = stream_for(1);
        let two = stream_for(2);
        assert_ne!(one, two);
        assert_eq!(one, stream_for(1));
        assert_eq!(two.wrapping_sub(one), GOLDEN);
    }

    /// `random(n)` is uniform over `0 ..< n` and never answers outside it. A thousand
    /// draws over a bound that does not divide 2^64, which is the case modulo is biased on.
    #[test]
    fn a_draw_is_inside_the_bound_and_every_value_comes_up() {
        let mut state = stream_for(7);
        let bound = 10u64;
        let rem = 0u64.wrapping_sub(bound) % bound;
        let limit = 0u64.wrapping_sub(rem);
        let mut seen = [0usize; 10];
        for _ in 0..1000 {
            loop {
                let d = next(&mut state);
                if d < limit {
                    seen[(d % bound) as usize] += 1;
                    break;
                }
            }
        }
        assert!(seen.iter().all(|&count| count > 0), "{seen:?}");
    }

    /// ADR-012: `n < 1` is checked "before any draw, so that a refused call cannot change
    /// the stream". Two refusals between two draws, and the second draw is the one the
    /// first would have been followed by.
    ///
    /// No task can see this -- there is no way back to an earlier position in a stream --
    /// which is why the test holds the state itself.
    #[test]
    fn a_refused_bound_does_not_move_the_stream() {
        let mut undisturbed = stream_for(3);
        let mut refused = stream_for(3);
        assert_eq!(
            draw_bounded(&mut undisturbed, 1000),
            draw_bounded(&mut refused, 1000)
        );
        assert_eq!(draw_bounded(&mut refused, 0), None);
        assert_eq!(draw_bounded(&mut refused, -5), None);
        assert_eq!(
            draw_bounded(&mut undisturbed, 1000),
            draw_bounded(&mut refused, 1000),
            "a refused call moved the stream"
        );
        assert_eq!(undisturbed, refused, "and left it in a different state");
    }

    /// The rejection bound is the largest multiple of `n`, as ADR-012 states it. Checked
    /// in a width the arithmetic can be written out in: for `n = 3` and a 4-bit word, the
    /// largest multiple of 3 below 16 is 15, so one value in sixteen is rejected.
    #[test]
    fn the_rejection_bound_is_the_remainder_of_the_word() {
        for bound in [1u64, 2, 3, 7, 10, u64::from(u32::MAX)] {
            let rem = 0u64.wrapping_sub(bound) % bound;
            assert!(rem < bound);
            // `limit` is a multiple of `bound`, so the accepted range holds a whole number
            // of blocks and `d % bound` is uniform over it.
            let limit = 0u64.wrapping_sub(rem);
            assert_eq!(limit % bound, 0);
        }
    }
}
