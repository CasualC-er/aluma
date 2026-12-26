//! Run-time `fixed` arithmetic [7.4] (`abi.md` §11.1).
//!
//! The arithmetic itself is `alm_core::decimal`, so that `almc0`'s constant folding and
//! the runtime cannot disagree about a rounding mode or an overflow boundary (ADR-002).
//! This file is the storage: how a decimal sits in the heap, and the entry points
//! generated code calls.
//!
//! **A `fixed` place holds a pointer, not the digits.** [7.4] makes the intermediates of
//! `+`, `-` and `*` "exact however many digits they need", so a decimal is
//! variable-length and cannot live in a frame word (abi §3.1, ADR-007).

use alm_core::abi;
use alm_core::decimal::{Decimal, Rounding};

use crate::raise;

/// The descriptor every decimal is allocated and released against.
///
/// Kind 0 — a decimal holds no references, so a release frees the object and walks
/// nothing — and one word an element, the limbs being the elements.
struct Shared<T>(T);
unsafe impl<T> Sync for Shared<T> {}
static DECIMAL: Shared<crate::TypeDesc> = Shared(crate::TypeDesc {
    kind: 0,
    element_bytes: abi::WORD as i32,
    units: 0,
    count: 0,
    members: std::ptr::null(),
});

pub(crate) fn decimal_type() -> *const crate::TypeDesc {
    &DECIMAL.0
}

/// The scale and sign share the first payload word: the scale in the low 32 bits, the
/// sign in bit 32. A scale is at most 2³² - 1 (ir §2.2), so the two never collide.
const SIGN_BIT: u64 = 1 << 32;

/// Read a decimal out of the heap. `nil` reads as zero.
///
/// A `fixed` place that was never written holds `nil`, and [3.3] gives every slot a zero
/// value, so `nil` *is* zero here rather than an error.
///
/// # Safety
/// `object` is a decimal as this file lays one out, or null.
pub(crate) unsafe fn read(object: *const u8) -> Decimal {
    if object.is_null() {
        return Decimal::zero();
    }
    let header = unsafe { object.cast::<u64>().read() };
    let scale = (header & 0xffff_ffff) as u32;
    let negative = header & SIGN_BIT != 0;
    let count = unsafe {
        object
            .offset(abi::object::LENGTH as isize)
            .cast::<i64>()
            .read()
    } as usize;
    // One word of header, then the limbs.
    let mut limbs = Vec::with_capacity(count.saturating_sub(1));
    for i in 1..count {
        limbs.push(unsafe { object.cast::<u64>().add(i).read() });
    }
    Decimal::from_limbs18(&limbs, scale, negative)
}

/// Put a decimal in the heap.
///
/// Null when the allocation would pass the memory limit, `OutOfMemory` already raised
/// [8.5]: the result is the object, so there is no status to return.
pub(crate) fn write(value: &Decimal) -> *mut u8 {
    let limbs = value.to_limbs18();
    // Sound: `decimal_type()` is a constant of exactly this shape, and the length is the
    // words the payload needs.
    let object = unsafe { crate::alm_new(decimal_type(), limbs.len() as i64 + 1) };
    if object.is_null() {
        return object;
    }
    let mut header = u64::from(value.scale());
    if value.is_negative() {
        header |= SIGN_BIT;
    }
    unsafe { object.cast::<u64>().write(header) };
    for (i, limb) in limbs.iter().enumerate() {
        unsafe { object.cast::<u64>().add(i + 1).write(*limb) };
    }
    object
}

/// `(ptr digits, i64 scale, i64 negative) -> ptr` — a `fixed` constant (abi §11.1).
///
/// The digits arrive as text because that is how the artifact carries them (ir §2.3): the
/// limb radix is `almc0`'s choice and must not reach the artifact, or the two compilers
/// would have to agree about a radix the source does not mention.
///
/// # Safety
/// `digits` is NUL-terminated ASCII in the program's own data.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alm_dec_literal(digits: *const u8, scale: i64, negative: i64) -> *mut u8 {
    let text = unsafe { crate::report::cstr(digits) };
    // `almc0` wrote these digits from a literal it had already accepted, so a value that
    // does not parse is a corrupted artifact and not a program error.
    let Some(value) = Decimal::from_digits(&text, scale as u32, negative != 0) else {
        raise(alm_core::Predefined::FormatError);
        return std::ptr::null_mut();
    };
    write(&value)
}

/// `(ptr a) -> ptr` — a fresh decimal with the same value.
///
/// A `copy` of a `fixed` allocates: the place that holds a decimal owns its storage, so
/// two places sharing one object would be released twice. Decimals are immutable, so
/// sharing would otherwise be safe; it is the giving back that forbids it.
///
/// # Safety
/// `a` is a decimal, or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alm_dec_copy(a: *const u8) -> *mut u8 {
    if a.is_null() {
        return std::ptr::null_mut();
    }
    write(&unsafe { read(a) })
}

/// `(ptr a) -> i64` — the limb count [8.4] prices by.
///
/// A property of the *value* and not of the text: [7.4]'s intermediates have no declared
/// precision, so a constant here would be a guess and the two compilers would have to
/// guess alike (ir §3.8).
///
/// # Safety
/// `a` is a decimal, or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alm_dec_limbs(a: *const u8) -> i64 {
    // At least one: [8.4]'s `⌈p / 18⌉` is 1 for any precision, so a zero costs a step
    // like anything else.
    unsafe { read(a) }.to_limbs18().len().max(1) as i64
}

/// `(i32 op, ptr a, ptr b) -> ptr` — exact `+`, `-`, `*` [7.4].
///
/// Exact and unbounded, so none of the three can fail on the value: "the intermediates of
/// `+ - *` are exact however many digits they need". Only the allocation can fail.
///
/// # Safety
/// `a` and `b` are decimals, or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alm_dec_arith(op: i32, a: *const u8, b: *const u8) -> *mut u8 {
    let (x, y) = unsafe { (read(a), read(b)) };
    let value = match op {
        0 => x.add(&y),
        1 => x.sub(&y),
        2 => x.mul(&y),
        // Unreachable from generated code: `almbe` emits only the three.
        _ => {
            raise(alm_core::Predefined::Overflow);
            return std::ptr::null_mut();
        }
    };
    write(&value)
}

/// `(ptr a) -> ptr` — negation, which is exact and free [7.4].
///
/// # Safety
/// `a` is a decimal, or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alm_dec_neg(a: *const u8) -> *mut u8 {
    write(&unsafe { read(a) }.negated())
}

/// `(ptr a, ptr b) -> i64` — -1, 0 or 1 by value [7.4].
///
/// By **value**, not by representation: "comparison is by numeric value, so
/// `1v5 = 1v50`".
///
/// # Safety
/// `a` and `b` are decimals, or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alm_dec_cmp(a: *const u8, b: *const u8) -> i64 {
    let (x, y) = unsafe { (read(a), read(b)) };
    match x.compare(&y) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

/// The rounding mode an ABI argument names.
///
/// One encoding, `ir::RoundMode::tag`, is used by the textual IR, by the artifact and by
/// this argument, so the mapping is read from `alm_core` rather than restated: a second
/// table here would differ from the artifact's by one row and the difference would be a
/// program rounding the wrong way.
pub(crate) fn mode_of(mode: i64) -> Rounding {
    let named = u8::try_from(mode)
        .ok()
        .and_then(alm_core::ir::RoundMode::from_tag)
        .flatten();
    match named {
        Some(alm_core::ir::RoundMode::HalfEven) => Rounding::HalfEven,
        Some(alm_core::ir::RoundMode::Down) => Rounding::Down,
        Some(alm_core::ir::RoundMode::Up) => Rounding::Up,
        Some(alm_core::ir::RoundMode::Floor) => Rounding::Floor,
        Some(alm_core::ir::RoundMode::Ceiling) => Rounding::Ceiling,
        // `HalfAway`, and tag 0, which names no mode: a rounding step rounds half away
        // from zero [7.4] and `lost` decides whether that was allowed.
        Some(alm_core::ir::RoundMode::HalfAway) | None => Rounding::HalfAway,
    }
}

/// A rounding step's outcome [7.4]: `LostPrecision` unless the statement said `rounded`.
///
/// `rounded` is the whole of the single-rounding rule the runtime can see — which
/// digits are lost is this call's business, and *how many* roundings a statement is
/// allowed is the compiler's (`almc0::check`).
fn lost(rounded: i64) -> i32 {
    if rounded != 0 {
        abi::status::OK
    } else {
        raise(alm_core::Predefined::LostPrecision);
        abi::status::RAISED
    }
}

/// `(ptr out, ptr a, ptr b, i64 scale, i64 mode, i64 rounded) -> i32` — `fixed` division.
///
/// The only inexact decimal operation and the only one that can raise `LostPrecision`
/// [7.4]. `DivideByZero` first: there is no quotient to round.
///
/// # Safety
/// `out` is the caller's place for a `fixed`; `a` and `b` are decimals, or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alm_dec_div(
    out: *mut *mut u8,
    a: *const u8,
    b: *const u8,
    scale: i64,
    mode: i64,
    rounded: i64,
) -> i32 {
    let (x, y) = unsafe { (read(a), read(b)) };
    if y.is_zero() {
        raise(alm_core::Predefined::DivideByZero);
        return abi::status::RAISED;
    }
    let Some((value, inexact)) = x.divide(&y, scale as u32, mode_of(mode)) else {
        raise(alm_core::Predefined::DivideByZero);
        return abi::status::RAISED;
    };
    // The quotient is written whether or not digits were lost, because a handler that
    // catches `LostPrecision` and carries on sees the rounded value — [7.4] makes the
    // exception about the loss, not about the result being unusable.
    let object = write(&value);
    if object.is_null() {
        return abi::status::RAISED;
    }
    unsafe { out.write(object) };
    if inexact {
        lost(rounded)
    } else {
        abi::status::OK
    }
}

/// `(ptr out, ptr a, i64 scale, i64 mode, i64 rounded) -> i32` — `rescale` [7.4].
///
/// Also the implicit rescale at an assignment, which is the same operation with the
/// destination's scale.
///
/// # Safety
/// `out` is the caller's place for a `fixed`; `a` is a decimal, or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alm_dec_rescale(
    out: *mut *mut u8,
    a: *const u8,
    scale: i64,
    mode: i64,
    rounded: i64,
) -> i32 {
    let (value, inexact) = unsafe { read(a) }.rescale(scale as u32, mode_of(mode));
    let object = write(&value);
    if object.is_null() {
        return abi::status::RAISED;
    }
    unsafe { out.write(object) };
    if inexact {
        lost(rounded)
    } else {
        abi::status::OK
    }
}

/// `(ptr out, ptr a, i64 precision, i64 scale) -> i32` — the range check at an
/// assignment [7.4].
///
/// A value whose integer part needs more digits than `p - s` raises `Overflow`. Separate
/// from the rescale because they are different failures: one is digits lost at the
/// bottom, the other digits that do not fit at the top.
///
/// # Safety
/// `a` is a decimal, or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alm_dec_fits(a: *const u8, precision: i64, scale: i64) -> i32 {
    if unsafe { read(a) }.fits_integer_part(precision as u32, scale as u32) {
        abi::status::OK
    } else {
        raise(alm_core::Predefined::Overflow);
        abi::status::RAISED
    }
}

/// `(ptr out, ptr a) -> i32` — a scale-0 decimal as an `int` word, or `Overflow`.
///
/// [7.4]: "a `fixed` is assigned to an `int` under the assignment rule above", and "Too
/// many integer digits raises `Overflow`". The fractional digits are already gone when
/// this runs -- the rescale to scale 0 in front of it is the rounding step that loses
/// them, and it is there that `LostPrecision` is raised.
///
/// A null source is 0, as every other decimal entry point reads one: [3.3] makes 0 the
/// zero value of a `fixed`, and a frame slot starts zeroed (abi §6).
///
/// # Safety
/// `out` is the caller's place for an `int`; `a` is a scale-0 decimal, or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alm_dec_to_int(out: *mut i64, a: *const u8) -> i32 {
    let value = unsafe { read(a) };
    debug_assert_eq!(value.scale(), 0, "a rescale to scale 0 comes first");
    let Some(n) = value.to_i64() else {
        // "Too many integer digits raises `Overflow`" [7.4]. An `int` is a checked 64-bit
        // integer [7.3], so what does not fit in one is too many digits for it, whatever
        // the `fixed` type's declared precision was.
        raise(alm_core::Predefined::Overflow);
        return abi::status::RAISED;
    };
    // Sound: the caller's place for an `int`.
    unsafe { out.write(n) };
    abi::status::OK
}

/// `(ptr a) -> i64` — the scale of a stored decimal, for `scaleOf` on a value [9.5].
///
/// # Safety
/// `a` is a decimal, or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alm_dec_scale(a: *const u8) -> i64 {
    i64::from(unsafe { read(a) }.scale())
}

// ---------------------------------------------------------------------------
// §12 The numeric built-ins of [9.5] and [9.2]
//
// Every one is an ordinary Alúma procedure by the time it is called (abi §5): `%out`
// first, then a pointer per argument, an `i32` status out. The names carry a `$`
// because only the compiler may name them (`library::EMITTED`).
// ---------------------------------------------------------------------------

/// Hand a decimal back through `%out`, or report that there was no room for it.
///
/// # Safety
/// `out` is the caller's place for a `fixed`.
unsafe fn answer(out: *mut *mut u8, value: &Decimal) -> i32 {
    let object = write(value);
    if object.is_null() {
        return abi::status::RAISED;
    }
    unsafe { out.write(object) };
    abi::status::OK
}

/// `abs(x)` on an `int` [9.5]: "`abs` of the smallest `int` raises `Overflow`".
///
/// # Safety
/// `x` is a place holding an `int`.
#[unsafe(export_name = "alm.std.int$abs")]
pub unsafe extern "C" fn int_abs(out: *mut i64, x: *const i64) -> i32 {
    match unsafe { x.read() }.checked_abs() {
        Some(v) => {
            unsafe { out.write(v) };
            abi::status::OK
        }
        // `i64::MIN` has no positive counterpart [7.3].
        None => {
            raise(alm_core::Predefined::Overflow);
            abi::status::RAISED
        }
    }
}

/// `min(a, b)` and `max(a, b)` on `int`s [9.5]. Total.
///
/// # Safety
/// `a` and `b` are places holding `int`s.
#[unsafe(export_name = "alm.std.int$min")]
pub unsafe extern "C" fn int_min(out: *mut i64, a: *const i64, b: *const i64) -> i32 {
    unsafe { out.write(a.read().min(b.read())) };
    abi::status::OK
}

/// # Safety
/// `a` and `b` are places holding `int`s.
#[unsafe(export_name = "alm.std.int$max")]
pub unsafe extern "C" fn int_max(out: *mut i64, a: *const i64, b: *const i64) -> i32 {
    unsafe { out.write(a.read().max(b.read())) };
    abi::status::OK
}

/// `sign(x)` on an `int` [9.5]: -1, 0 or 1. Total.
///
/// # Safety
/// `x` is a place holding an `int`.
#[unsafe(export_name = "alm.std.int$sign")]
pub unsafe extern "C" fn int_sign(out: *mut i64, x: *const i64) -> i32 {
    unsafe { out.write(x.read().signum()) };
    abi::status::OK
}

/// `power(b, e)` on an `int` [9.5]: "`e` ... must not be negative (`NegativeSize`). For
/// an `int` base the result is an `int`, with `Overflow` as usual".
///
/// The loop is here rather than unrolled by the compiler because `e` need not be a
/// constant for an `int` base, and [8.4] prices `int` arithmetic as free — there is no
/// row to charge per multiplication.
///
/// # Safety
/// `b` and `e` are places holding `int`s.
#[unsafe(export_name = "alm.std.int$power")]
pub unsafe extern "C" fn int_power(out: *mut i64, b: *const i64, e: *const i64) -> i32 {
    let (base, exponent) = unsafe { (b.read(), e.read()) };
    if exponent < 0 {
        raise(alm_core::Predefined::NegativeSize);
        return abi::status::RAISED;
    }
    // The three bases whose powers never grow are answered in closed form, because the
    // loop below is only bounded by `Overflow`: with `|base| <= 1` nothing ever
    // overflows, so `power(1, maxint)` ran 9.2e18 uninterruptible, uncharged iterations.
    // [8.4] prices `int` arithmetic as free, so there is no row to charge per
    // multiplication and no budget to stop it -- the loop has to be bounded instead.
    match base {
        0 => {
            // 0^0 is 1; every other power of 0 is 0.
            unsafe { out.write(i64::from(exponent == 0)) };
            return abi::status::OK;
        }
        1 => {
            unsafe { out.write(1) };
            return abi::status::OK;
        }
        -1 => {
            unsafe { out.write(if exponent % 2 == 0 { 1 } else { -1 }) };
            return abi::status::OK;
        }
        _ => {}
    }
    // `|base| >= 2`, so the accumulator at least doubles each time and `Overflow` arrives
    // within 63 iterations whatever the exponent is.
    let mut acc: i64 = 1;
    for _ in 0..exponent {
        // Checked, not wrapping: [9.5] says "with `Overflow` as usual", and [7.3] makes
        // every `int` operation checked.
        let Some(next) = acc.checked_mul(base) else {
            raise(alm_core::Predefined::Overflow);
            return abi::status::RAISED;
        };
        acc = next;
    }
    unsafe { out.write(acc) };
    abi::status::OK
}

/// `abs(x)` on a `fixed` [9.5], keeping its scale. Exact, so it cannot fail.
///
/// # Safety
/// `out` is the caller's place for a `fixed`; `x` is a decimal, or null.
#[unsafe(export_name = "alm.std.fixed$abs")]
pub unsafe extern "C" fn fixed_abs(out: *mut *mut u8, x: *const *const u8) -> i32 {
    let v = unsafe { read(x.read()) };
    let made = if v.is_negative() { v.negated() } else { v };
    unsafe { answer(out, &made) }
}

/// `min(a, b)` and `max(a, b)` on `fixed` values, at scale `k` [9.5].
///
/// "For `fixed` the result has the larger scale of its operands", which the compiler
/// computes and passes: rescaling the chosen value *up* to it fills in zeros and loses
/// nothing, so neither of these is a rounding step.
///
/// # Safety
/// `out` is the caller's place for a `fixed`; `a` and `b` are decimals, or null; `k` is
/// a place holding an `int`.
#[unsafe(export_name = "alm.std.fixed$min")]
pub unsafe extern "C" fn fixed_min(
    out: *mut *mut u8,
    a: *const *const u8,
    b: *const *const u8,
    k: *const i64,
) -> i32 {
    unsafe { extremum(out, a, b, k, std::cmp::Ordering::Greater) }
}

/// # Safety
/// As [`fixed_min`].
#[unsafe(export_name = "alm.std.fixed$max")]
pub unsafe extern "C" fn fixed_max(
    out: *mut *mut u8,
    a: *const *const u8,
    b: *const *const u8,
    k: *const i64,
) -> i32 {
    unsafe { extremum(out, a, b, k, std::cmp::Ordering::Less) }
}

/// The shared half of `min` and `max`: `reject` is the comparison that rules `a` out.
///
/// # Safety
/// As [`fixed_min`].
unsafe fn extremum(
    out: *mut *mut u8,
    a: *const *const u8,
    b: *const *const u8,
    k: *const i64,
    reject: std::cmp::Ordering,
) -> i32 {
    let (x, y) = unsafe { (read(a.read()), read(b.read())) };
    let chosen = if x.compare(&y) == reject { y } else { x };
    let scale = unsafe { k.read() };
    // Exact in this direction, so the `inexact` flag cannot be set; asserting that would
    // be asserting what `rescale` means, so the flag is simply not consulted.
    let (made, _) = chosen.rescale(scale as u32, Rounding::HalfAway);
    unsafe { answer(out, &made) }
}

/// `sign(x)` on a `fixed` [9.5]: -1, 0 or 1. Total.
///
/// # Safety
/// `x` is a decimal, or null.
#[unsafe(export_name = "alm.std.fixed$sign")]
pub unsafe extern "C" fn fixed_sign(out: *mut i64, x: *const *const u8) -> i32 {
    let v = unsafe { read(x.read()) };
    let sign = if v.is_zero() {
        0
    } else if v.is_negative() {
        -1
    } else {
        1
    };
    unsafe { out.write(sign) };
    abi::status::OK
}

/// `units(x)` [9.5]: "the `int` count of the smallest units of the `fixed` `x`, that is
/// `x` times 10 to the power `scaleOf(x)`: `units(12v50)` is 1250; `Overflow` if it does
/// not fit".
///
/// The coefficient is what the storage already holds (§11.1), so nothing is multiplied:
/// the value is read at scale 0 with its digits unchanged.
///
/// # Safety
/// `x` is a decimal, or null.
#[unsafe(export_name = "alm.std.fixed$units")]
pub unsafe extern "C" fn fixed_units(out: *mut i64, x: *const *const u8) -> i32 {
    let v = unsafe { read(x.read()) };
    let coefficient = Decimal::from_digits(&v.unscaled_digits(), 0, v.is_negative());
    match coefficient.and_then(|c| c.to_i64()) {
        Some(n) => {
            unsafe { out.write(n) };
            abi::status::OK
        }
        None => {
            raise(alm_core::Predefined::Overflow);
            abi::status::RAISED
        }
    }
}

/// `floor(x)`, `ceiling(x)` and `truncate(x)` on a `fixed` [9.5]: "the `int` nearest to
/// `x` rounding toward minus infinity, toward plus infinity, or toward zero ...
/// `Overflow` if the result does not fit".
///
/// One procedure and a mode, because that is the only way the three differ. **Not** a
/// rounding step: [7.4] lists the rounding steps and these are not among them, so a
/// discarded fraction is the point of the call and never `LostPrecision`.
///
/// # Safety
/// `x` is a decimal, or null; `mode` is a place holding an `int`.
#[unsafe(export_name = "alm.std.fixed$whole")]
pub unsafe extern "C" fn fixed_whole(out: *mut i64, x: *const *const u8, mode: *const i64) -> i32 {
    let v = unsafe { read(x.read()) };
    let (whole, _) = v.rescale(0, mode_of(unsafe { mode.read() }));
    match whole.to_i64() {
        Some(n) => {
            unsafe { out.write(n) };
            abi::status::OK
        }
        None => {
            raise(alm_core::Predefined::Overflow);
            abi::status::RAISED
        }
    }
}

/// `fromUnits(n, k)` [9.5]: "the exact `fixed` of scale `k` (a constant) whose value is
/// `n` divided by 10 to the power `k`".
///
/// Also the `int`-to-`fixed` conversion of [7.4]'s "an `int` acts as a `fixed` of scale
/// 0", which is this procedure with `k` of 0. Exact either way: the coefficient *is* `n`
/// and only the scale is chosen, so there is nothing to round and nothing to overflow.
///
/// # Safety
/// `out` is the caller's place for a `fixed`; `n` and `k` are places holding `int`s.
#[unsafe(export_name = "alm.std.fixed$fromUnits")]
pub unsafe extern "C" fn fixed_from_units(out: *mut *mut u8, n: *const i64, k: *const i64) -> i32 {
    let (units, scale) = unsafe { (n.read(), k.read()) };
    // Through the digits rather than through `abs`, because `i64::MIN` has no positive
    // magnitude to take [7.3] and is a perfectly ordinary `n` here.
    let coefficient = Decimal::from_i64(units);
    let Some(made) = Decimal::from_digits(
        &coefficient.unscaled_digits(),
        scale as u32,
        coefficient.is_negative(),
    ) else {
        // The checker holds `k` to `--max-digits` [7.4], so there is no reachable way to
        // ask for more digits than a decimal can hold.
        raise(alm_core::Predefined::Overflow);
        return abi::status::RAISED;
    };
    unsafe { answer(out, &made) }
}

/// `fixedStr(x)` [9.2]: "the decimal text of a `fixed` value with all its scale digits".
///
/// # Safety
/// `out` is the caller's place for a `String`; `x` is a decimal, or null.
#[unsafe(export_name = "alm.std.fixed$str")]
pub unsafe extern "C" fn fixed_str(out: *mut *mut u8, x: *const *const u8) -> i32 {
    let v = unsafe { read(x.read()) };
    let object = crate::text::new(&v.to_text());
    if object.is_null() {
        return abi::status::RAISED;
    }
    unsafe { out.write(object) };
    abi::status::OK
}

/// `strFixed(s, k)` [9.2]: "the number written in `s` as an exact `fixed` of scale `k`".
///
/// One of [7.4]'s rounding steps, which is why `rounded` is an argument: text with more
/// fractional digits than `k` loses them, and that raises `LostPrecision` unless the
/// statement said `rounded`. Text that is not a number at all is `FormatError` [9.2],
/// and `nil` is `NilReference` — a string that names nothing has no number in it.
///
/// # Safety
/// `out` is the caller's place for a `fixed`; `s` is a place holding a `String`; `k` and
/// `rounded` are places holding `int`s.
#[unsafe(export_name = "alm.std.fixed$parse")]
pub unsafe extern "C" fn fixed_parse(
    out: *mut *mut u8,
    s: *const *const u8,
    k: *const i64,
    rounded: *const i64,
) -> i32 {
    let object = unsafe { s.read() };
    if object.is_null() {
        raise(alm_core::Predefined::NilReference);
        return abi::status::RAISED;
    }
    let text = match unsafe { crate::text::text_or_raise(object) } {
        Ok(t) => t,
        Err(status) => return status,
    };
    let Some(value) = Decimal::parse(&text) else {
        raise(alm_core::Predefined::FormatError);
        return abi::status::RAISED;
    };
    let scale = unsafe { k.read() } as u32;
    // Half away from zero is what `rounded` does [7.4]; `strFixed` takes no mode, so
    // this is the only rounding it can perform.
    let (made, inexact) = value.rescale(scale, Rounding::HalfAway);
    let status = unsafe { answer(out, &made) };
    if status != abi::status::OK {
        return status;
    }
    if inexact {
        lost(unsafe { rounded.read() })
    } else {
        abi::status::OK
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A place holding one `int`, as abi §5 passes every argument.
    fn place(v: i64) -> i64 {
        v
    }

    /// The lock, and a memory limit generous enough to allocate under.
    ///
    /// A test binary never runs `alm_task`, so the limit starts at zero and every
    /// allocation is refused — which looks exactly like a bug in the thing being tested.
    fn ready() -> crate::tests::Alone {
        let held = crate::tests::alone();
        crate::task().limit = 1 << 20;
        held
    }

    /// The bug this exists for: the rounding mode had two encodings, one in `almbe`
    /// (0-based, `Floor` = 4) and one in the artifact (`RoundMode::tag`, `Floor` = 5).
    /// Each agreed with its only reader, so nothing failed until a third caller passed a
    /// mode through. There is one encoding now, and this is where it is pinned.
    #[test]
    fn a_mode_byte_means_what_the_artifact_says_it_means() {
        for mode in [
            alm_core::ir::RoundMode::HalfAway,
            alm_core::ir::RoundMode::HalfEven,
            alm_core::ir::RoundMode::Down,
            alm_core::ir::RoundMode::Up,
            alm_core::ir::RoundMode::Floor,
            alm_core::ir::RoundMode::Ceiling,
        ] {
            let tag = i64::from(alm_core::ir::RoundMode::tag(Some(mode)));
            let want = match mode {
                alm_core::ir::RoundMode::HalfAway => Rounding::HalfAway,
                alm_core::ir::RoundMode::HalfEven => Rounding::HalfEven,
                alm_core::ir::RoundMode::Down => Rounding::Down,
                alm_core::ir::RoundMode::Up => Rounding::Up,
                alm_core::ir::RoundMode::Floor => Rounding::Floor,
                alm_core::ir::RoundMode::Ceiling => Rounding::Ceiling,
            };
            assert_eq!(mode_of(tag), want, "{} came back wrong", mode.name());
        }
        // Tag 0 names no mode, which is a rounding step: half away from zero [7.4].
        assert_eq!(mode_of(0), Rounding::HalfAway);
    }

    /// "`abs` of the smallest `int` raises `Overflow`" [9.5] — the one case a `-x` would
    /// get wrong, and the reason this is a checked call rather than arithmetic.
    #[test]
    fn abs_of_the_smallest_int_overflows() {
        let _guard = crate::tests::alone();
        let mut out = 0i64;
        let x = place(-7);
        assert_eq!(unsafe { int_abs(&mut out, &x) }, abi::status::OK);
        assert_eq!(out, 7);
        let x = place(i64::MIN);
        assert_eq!(unsafe { int_abs(&mut out, &x) }, abi::status::RAISED);
    }

    /// "`e` ... must not be negative (`NegativeSize`) ... with `Overflow` as usual"
    /// [9.5], and `power(b, 0)` is 1 for every base.
    #[test]
    fn int_power_is_checked_at_both_ends() {
        let _guard = crate::tests::alone();
        let mut out = 0i64;
        let (b, e) = (place(3), place(4));
        assert_eq!(unsafe { int_power(&mut out, &b, &e) }, abi::status::OK);
        assert_eq!(out, 81);
        let (b, e) = (place(99), place(0));
        assert_eq!(unsafe { int_power(&mut out, &b, &e) }, abi::status::OK);
        assert_eq!(out, 1);
        let (b, e) = (place(2), place(-1));
        assert_eq!(unsafe { int_power(&mut out, &b, &e) }, abi::status::RAISED);
        // 2^63 does not fit, and a wrapping multiply would answer `i64::MIN`.
        let (b, e) = (place(2), place(63));
        assert_eq!(unsafe { int_power(&mut out, &b, &e) }, abi::status::RAISED);
    }

    /// `min` and `max` on `int`s, and `sign`. Total, so the point is the answers.
    #[test]
    fn the_int_comparisons_answer_as_the_table_says() {
        let _guard = crate::tests::alone();
        let mut out = 0i64;
        let (a, b) = (place(3), place(7));
        assert_eq!(unsafe { int_min(&mut out, &a, &b) }, abi::status::OK);
        assert_eq!(out, 3);
        assert_eq!(unsafe { int_max(&mut out, &a, &b) }, abi::status::OK);
        assert_eq!(out, 7);
        for (v, want) in [(-5, -1), (0, 0), (5, 1)] {
            let x = place(v);
            assert_eq!(unsafe { int_sign(&mut out, &x) }, abi::status::OK);
            assert_eq!(out, want, "sign({v})");
        }
    }

    /// Build a decimal in the heap and hand back a place holding it, as a caller would.
    fn stored(text: &str) -> *mut u8 {
        write(&Decimal::parse(text).expect("a number"))
    }

    /// "`units(12v50)` is 1250" [9.5] — the coefficient, not the value, which is the
    /// whole of the difference between `units` and `truncate`.
    #[test]
    fn units_is_the_coefficient_and_truncate_is_the_value() {
        let _guard = ready();
        let object = stored("12.50");
        assert!(!object.is_null());
        let place: *const u8 = object;
        let mut out = 0i64;
        assert_eq!(unsafe { fixed_units(&mut out, &place) }, abi::status::OK);
        assert_eq!(out, 1250);
        let down = i64::from(alm_core::ir::RoundMode::tag(Some(
            alm_core::ir::RoundMode::Down,
        )));
        assert_eq!(
            unsafe { fixed_whole(&mut out, &place, &down) },
            abi::status::OK
        );
        assert_eq!(out, 12);
    }

    /// "the `int` nearest to `x` rounding toward minus infinity, toward plus infinity,
    /// or toward zero" [9.5], on the value the reference uses to tell them apart.
    #[test]
    fn whole_rounds_the_three_ways_the_table_names() {
        let _guard = ready();
        let object = stored("-2.5");
        assert!(!object.is_null());
        let place: *const u8 = object;
        let mut out = 0i64;
        for (mode, want) in [
            (alm_core::ir::RoundMode::Floor, -3),
            (alm_core::ir::RoundMode::Ceiling, -2),
            (alm_core::ir::RoundMode::Down, -2),
        ] {
            let tag = i64::from(alm_core::ir::RoundMode::tag(Some(mode)));
            assert_eq!(
                unsafe { fixed_whole(&mut out, &place, &tag) },
                abi::status::OK,
                "{}",
                mode.name()
            );
            assert_eq!(out, want, "{} of -2.5", mode.name());
        }
    }

    /// "`fromUnits(1250, 2)` is `12v50`" [9.5], and the `int` conversion [7.4] needs is
    /// the same call with `k` of 0.
    #[test]
    fn from_units_places_the_point_without_computing() {
        let _guard = ready();
        let mut out: *mut u8 = std::ptr::null_mut();
        let (n, k) = (place(1250), place(2));
        assert_eq!(
            unsafe { fixed_from_units(&mut out, &n, &k) },
            abi::status::OK
        );
        assert_eq!(unsafe { read(out) }.to_text(), "12.50");
        // `i64::MIN` has no positive magnitude, which is why this does not go through
        // `abs`.
        let (n, k) = (place(i64::MIN), place(0));
        assert_eq!(
            unsafe { fixed_from_units(&mut out, &n, &k) },
            abi::status::OK
        );
        assert_eq!(unsafe { read(out) }.to_text(), i64::MIN.to_string());
    }

    /// `strFixed` is one of [7.4]'s rounding steps: text with more digits than `k` loses
    /// them, and that raises unless the statement said `rounded`.
    #[test]
    fn parsing_more_digits_than_the_scale_is_a_rounding_step() {
        let _guard = ready();
        let text = crate::text::new("1.25");
        assert!(!text.is_null());
        let place_text: *const u8 = text;
        let mut out: *mut u8 = std::ptr::null_mut();
        let (k, exact) = (place(2), place(0));
        assert_eq!(
            unsafe { fixed_parse(&mut out, &place_text, &k, &exact) },
            abi::status::OK
        );
        assert_eq!(unsafe { read(out) }.to_text(), "1.25");
        // One digit fewer than the text has: lost, and nothing said `rounded`.
        let k = place(1);
        assert_eq!(
            unsafe { fixed_parse(&mut out, &place_text, &k, &exact) },
            abi::status::RAISED
        );
        // The same call in a `rounded` statement rounds half away from zero instead.
        let rounded = place(1);
        assert_eq!(
            unsafe { fixed_parse(&mut out, &place_text, &k, &rounded) },
            abi::status::OK
        );
        assert_eq!(unsafe { read(out) }.to_text(), "1.3");
        // Not a number at all [9.2].
        let bad = crate::text::new("twelve");
        let bad_place: *const u8 = bad;
        assert_eq!(
            unsafe { fixed_parse(&mut out, &bad_place, &k, &exact) },
            abi::status::RAISED
        );
        // A `nil` string has no number in it [7.5].
        let nothing: *const u8 = std::ptr::null();
        assert_eq!(
            unsafe { fixed_parse(&mut out, &nothing, &k, &exact) },
            abi::status::RAISED
        );
    }
}
