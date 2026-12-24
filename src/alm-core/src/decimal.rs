//! Exact decimal arithmetic [7.4].
//!
//! `fixed(p, s)` is "an exact decimal number with at most `p` digits in total, of which
//! `s` follow the decimal point ... stored as an arbitrary-precision integer scaled by
//! 10ˢ". Intermediate results of `+`, `-` and `*` are exact however many digits they
//! need; only an assignment is range-checked. So the type here is **unbounded**: a
//! sign, a magnitude and a scale, with no precision limit of its own. Precision is a
//! property of a declared type, checked at an assignment, not of a value.
//!
//! One implementation, used from two places (ADR-002): the compiler folds constants
//! with it, and the runtime computes with it, so the two cannot disagree about a
//! rounding mode or a boundary.
//!
//! ## Representation
//!
//! Sign and magnitude, the magnitude in base 10⁹ limbs, little-endian, plus a scale.
//! Base 10⁹ keeps every limb product inside a `u64`.
//!
//! This is *not* the storage layout of a `fixed` at run time, which ADR-007 fixes at
//! base 10¹⁸ because the size table of [8.4] charges `⌈p / 18⌉` units and the step
//! table charges per limb. That radix is observable through those tables; this one is
//! not, because an unbounded intermediate is measured by neither. Keeping them apart
//! lets the compile-time arithmetic use whatever radix is easiest to get right.
//!
//! ## Division, and what it costs
//!
//! Long division, one decimal digit at a time, each digit found by trial subtraction.
//! Knuth's algorithm D would be faster and is a classic source of subtle bugs, so
//! correctness is readable off the code instead.
//!
//! **The cost is `digits(a) × limbs(b)`, measured, not assumed.** The remainder never
//! exceeds the divisor, so dividing by a small number is linear however large the
//! dividend: 40,000 digits by `2` is unmeasurable. Dividing two large numbers is
//! quadratic — 60,000 digits by 30,000 takes 1.55 s in a release build, and the growth
//! from 20,000 (0.23 s) is the expected 9× per 3×.
//!
//! Two bounds keep that from being a problem, and it is worth being explicit about which
//! applies where:
//!
//! - **At run time it is priced.** A stored `fixed(p, s)` occupies a fixed `⌈p / 18⌉`
//!   limbs decided by its declared precision (ADR-007), and [8.4] charges a divide "the
//!   product of the operands' limb counts". So a program that declares wide enough types
//!   to make division slow is charged for it in steps, against a budget that is a
//!   compiler option. The accounting is honest even where the implementation is naive.
//! - **At compile time it is not priced, only capped.** Constant folding is charged
//!   nothing, so the bound is `--max-digits` (default 1,000,000). A constant written with
//!   several hundred thousand digits on each side of a `/` would take minutes — which
//!   needs a megabyte of literal digits in the source to reach, and is a slow compile
//!   rather than a hang or a wrong answer.
//!
//! Replacing this with algorithm D belongs with the runtime's arithmetic (Phase 4),
//! where division is on a hot path and the differential suite can check the replacement
//! against this one.

use std::cmp::Ordering;

/// The rounding modes of [7.4].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Rounding {
    /// Nearest, ties away from zero. What `rounded` does.
    HalfAway,
    /// Nearest, ties to the even digit.
    HalfEven,
    /// Toward zero.
    Down,
    /// Away from zero.
    Up,
    /// Toward minus infinity.
    Floor,
    /// Toward plus infinity.
    Ceiling,
}

impl Rounding {
    /// The name [9.5] gives it, as a program writes it.
    pub const fn name(self) -> &'static str {
        match self {
            Rounding::HalfAway => "RoundHalfAway",
            Rounding::HalfEven => "RoundHalfEven",
            Rounding::Down => "RoundDown",
            Rounding::Up => "RoundUp",
            Rounding::Floor => "RoundFloor",
            Rounding::Ceiling => "RoundCeiling",
        }
    }

    pub fn from_name(name: &str) -> Option<Rounding> {
        [
            Rounding::HalfAway,
            Rounding::HalfEven,
            Rounding::Down,
            Rounding::Up,
            Rounding::Floor,
            Rounding::Ceiling,
        ]
        .into_iter()
        .find(|m| m.name() == name)
    }
}

/// Base of a limb. Chosen so that a product of two limbs fits a `u64`.
const BASE: u64 = 1_000_000_000;
const BASE_DIGITS: u32 = 9;

/// An exact decimal: sign, magnitude and scale.
///
/// The value is `(-1)^negative × magnitude × 10^-scale`. Zero is always positive, so
/// there is no negative zero to compare wrongly.
#[derive(Clone, Eq, Debug)]
pub struct Decimal {
    negative: bool,
    /// Base-10⁹ limbs, least significant first, no leading zero limbs.
    limbs: Vec<u64>,
    scale: u32,
}

/// Equality is **by value**, not by representation: [7.4] says "comparison is by
/// numeric value, so `1v5 = 1v50`". A derived `PartialEq` compares the scale too and
/// makes those two different, which is wrong everywhere at once — in `ConstValue`, in
/// an `assert_eq!`, in anything keyed by a value.
impl PartialEq for Decimal {
    fn eq(&self, other: &Self) -> bool {
        self.compare(other).is_eq()
    }
}

impl PartialOrd for Decimal {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Decimal {
    fn cmp(&self, other: &Self) -> Ordering {
        self.compare(other)
    }
}

impl std::hash::Hash for Decimal {
    /// Consistent with `PartialEq`, as it must be: two values that compare equal hash
    /// the same, so trailing fractional zeros are removed first.
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        let mut trimmed = self.clone();
        while trimmed.scale > 0 {
            let (lower, lost) = trimmed.rescale(trimmed.scale - 1, Rounding::Down);
            if lost {
                break;
            }
            trimmed = lower;
        }
        trimmed.negative.hash(state);
        trimmed.limbs.hash(state);
        trimmed.scale.hash(state);
    }
}

impl Decimal {
    pub fn zero() -> Decimal {
        Decimal {
            negative: false,
            limbs: Vec::new(),
            scale: 0,
        }
    }

    pub fn is_zero(&self) -> bool {
        self.limbs.is_empty()
    }

    pub fn is_negative(&self) -> bool {
        self.negative
    }

    pub fn scale(&self) -> u32 {
        self.scale
    }

    /// From an `int` [7.3], which "acts as a `fixed` of scale 0".
    pub fn from_i64(v: i64) -> Decimal {
        let negative = v < 0;
        // `unsigned_abs` so that `i64::MIN` works.
        let mut magnitude = v.unsigned_abs();
        let mut limbs = Vec::new();
        while magnitude > 0 {
            limbs.push(magnitude % BASE);
            magnitude /= BASE;
        }
        Decimal {
            negative,
            limbs,
            scale: 0,
        }
        .normalized()
    }

    /// From the digits and scale of a `fixed` literal [2]: `12v50` is `("1250", 2)`.
    ///
    /// The digits are the unscaled integer, most significant first. Returns `None` if
    /// anything other than ASCII digits appears.
    pub fn from_digits(digits: &str, scale: u32, negative: bool) -> Option<Decimal> {
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let mut limbs = Vec::new();
        let bytes = digits.as_bytes();
        // Chunk from the least significant end, nine digits at a time.
        let mut end = bytes.len();
        while end > 0 {
            let start = end.saturating_sub(BASE_DIGITS as usize);
            let chunk = std::str::from_utf8(&bytes[start..end]).ok()?;
            limbs.push(chunk.parse::<u64>().ok()?);
            end = start;
        }
        Some(
            Decimal {
                negative,
                limbs,
                scale,
            }
            .normalized(),
        )
    }

    /// Parse the number text of [9.2]: ASCII digits, an optional leading `-`, and for a
    /// fractional part a `.` with at least one digit on each side.
    ///
    /// "There is no `+`, no spaces, no exponent and no locale; empty text is a
    /// `FormatError`. Leading zeros are accepted."
    pub fn parse(text: &str) -> Option<Decimal> {
        let (negative, rest) = match text.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, text),
        };
        if rest.is_empty() {
            return None;
        }
        match rest.split_once('.') {
            None => Decimal::from_digits(rest, 0, negative),
            Some((whole, frac)) => {
                // "at least one digit on each side"
                if whole.is_empty() || frac.is_empty() {
                    return None;
                }
                let joined = format!("{whole}{frac}");
                Decimal::from_digits(&joined, frac.len() as u32, negative)
            }
        }
    }

    /// Drop leading zero limbs, and never keep a negative zero.
    fn normalized(mut self) -> Decimal {
        while self.limbs.last() == Some(&0) {
            self.limbs.pop();
        }
        if self.limbs.is_empty() {
            self.negative = false;
        }
        self
    }

    /// The number of digits in the magnitude: the `p` an assignment checks against.
    ///
    /// Zero has one digit, which matters because `fixed(1, 0)` must hold 0.
    pub fn digits(&self) -> u32 {
        match self.limbs.last() {
            None => 1,
            Some(top) => {
                let top_digits = top.to_string().len() as u32;
                (self.limbs.len() as u32 - 1) * BASE_DIGITS + top_digits
            }
        }
    }

    /// The digits before the decimal point, which is what `Overflow` is about: "too
    /// many integer digits raises `Overflow`".
    /// This can be **zero**, and must be: `0v05` has no integer digit, and a
    /// `fixed(2, 2)` holds -0.99 to 0.99, so forcing a minimum of one here would make
    /// that type reject every value it exists to hold. (`digits` does have a minimum
    /// of one, because zero is one digit for the total-precision check.)
    pub fn integer_digits(&self) -> u32 {
        let significant = match self.limbs.last() {
            None => 0,
            Some(top) => {
                let top_digits = top.to_string().len() as u32;
                (self.limbs.len() as u32 - 1) * BASE_DIGITS + top_digits
            }
        };
        significant.saturating_sub(self.scale)
    }

    /// Does this value fit a `fixed(p, s)` without losing an integer digit? [7.4]
    ///
    /// Only the integer part is asked about: whether the *fractional* digits fit is a
    /// separate question, whose answer is `LostPrecision` rather than `Overflow`, and
    /// which `rounded` can permit.
    pub fn fits_integer_part(&self, precision: u32, scale: u32) -> bool {
        self.integer_digits() <= precision.saturating_sub(scale)
    }

    // -- magnitude helpers --------------------------------------------------

    fn cmp_magnitude(a: &[u64], b: &[u64]) -> Ordering {
        if a.len() != b.len() {
            return a.len().cmp(&b.len());
        }
        for (x, y) in a.iter().rev().zip(b.iter().rev()) {
            if x != y {
                return x.cmp(y);
            }
        }
        Ordering::Equal
    }

    fn add_magnitude(a: &[u64], b: &[u64]) -> Vec<u64> {
        let mut out = Vec::with_capacity(a.len().max(b.len()) + 1);
        let mut carry = 0;
        for i in 0..a.len().max(b.len()) {
            let sum = a.get(i).copied().unwrap_or(0) + b.get(i).copied().unwrap_or(0) + carry;
            out.push(sum % BASE);
            carry = sum / BASE;
        }
        if carry > 0 {
            out.push(carry);
        }
        out
    }

    /// `a - b`, which the caller must know is not negative.
    fn sub_magnitude(a: &[u64], b: &[u64]) -> Vec<u64> {
        debug_assert!(Decimal::cmp_magnitude(a, b) != Ordering::Less);
        let mut out = Vec::with_capacity(a.len());
        let mut borrow = 0i64;
        for (i, limb) in a.iter().enumerate() {
            let mut d = *limb as i64 - b.get(i).copied().unwrap_or(0) as i64 - borrow;
            if d < 0 {
                d += BASE as i64;
                borrow = 1;
            } else {
                borrow = 0;
            }
            out.push(d as u64);
        }
        debug_assert_eq!(borrow, 0);
        out
    }

    fn mul_magnitude(a: &[u64], b: &[u64]) -> Vec<u64> {
        if a.is_empty() || b.is_empty() {
            return Vec::new();
        }
        let mut out = vec![0u64; a.len() + b.len()];
        for (i, &x) in a.iter().enumerate() {
            let mut carry = 0u64;
            for (j, &y) in b.iter().enumerate() {
                // x, y < 10^9, so the product is under 10^18 and fits a u64 with room
                // for the carry and the accumulator.
                let cur = out[i + j] + x * y + carry;
                out[i + j] = cur % BASE;
                carry = cur / BASE;
            }
            let mut k = i + b.len();
            while carry > 0 {
                let cur = out[k] + carry;
                out[k] = cur % BASE;
                carry = cur / BASE;
                k += 1;
            }
        }
        out
    }

    /// Multiply the magnitude by 10^k.
    fn shift_magnitude(limbs: &[u64], k: u32) -> Vec<u64> {
        if limbs.is_empty() {
            return Vec::new();
        }
        let whole = (k / BASE_DIGITS) as usize;
        let rest = k % BASE_DIGITS;
        let mut out = vec![0u64; whole];
        out.extend_from_slice(limbs);
        if rest > 0 {
            let factor = 10u64.pow(rest);
            let mut carry = 0;
            for limb in out.iter_mut().skip(whole) {
                let cur = *limb * factor + carry;
                *limb = cur % BASE;
                carry = cur / BASE;
            }
            while carry > 0 {
                out.push(carry % BASE);
                carry /= BASE;
            }
        }
        out
    }

    /// This value with its scale raised to `scale`, which loses nothing.
    fn with_scale_at_least(&self, scale: u32) -> Decimal {
        debug_assert!(scale >= self.scale);
        let k = scale - self.scale;
        if k == 0 {
            return self.clone();
        }
        Decimal {
            negative: self.negative,
            limbs: Decimal::shift_magnitude(&self.limbs, k),
            scale,
        }
        .normalized()
    }

    // -- arithmetic ---------------------------------------------------------

    pub fn negated(&self) -> Decimal {
        if self.is_zero() {
            return self.clone();
        }
        Decimal {
            negative: !self.negative,
            limbs: self.limbs.clone(),
            scale: self.scale,
        }
    }

    /// Exact addition, "with the larger of the two scales" [7.4].
    pub fn add(&self, other: &Decimal) -> Decimal {
        let scale = self.scale.max(other.scale);
        let a = self.with_scale_at_least(scale);
        let b = other.with_scale_at_least(scale);
        if a.negative == b.negative {
            return Decimal {
                negative: a.negative,
                limbs: Decimal::add_magnitude(&a.limbs, &b.limbs),
                scale,
            }
            .normalized();
        }
        match Decimal::cmp_magnitude(&a.limbs, &b.limbs) {
            Ordering::Equal => Decimal {
                negative: false,
                limbs: Vec::new(),
                scale,
            },
            Ordering::Greater => Decimal {
                negative: a.negative,
                limbs: Decimal::sub_magnitude(&a.limbs, &b.limbs),
                scale,
            }
            .normalized(),
            Ordering::Less => Decimal {
                negative: b.negative,
                limbs: Decimal::sub_magnitude(&b.limbs, &a.limbs),
                scale,
            }
            .normalized(),
        }
    }

    /// Exact subtraction, with the larger of the two scales [7.4].
    pub fn sub(&self, other: &Decimal) -> Decimal {
        self.add(&other.negated())
    }

    /// Exact multiplication: "the scales add" [7.4].
    ///
    /// The scales are added saturatingly. A scale comes from a literal's digits or a
    /// declared type, both bounded far below `u32::MAX` (the compiler refuses a
    /// precision over a million digits), so this cannot be reached by a program; it is
    /// here because a wrapped scale would be a silently wrong *value*, and overflow
    /// checks are on even in release builds (ADR-002) so the alternative is an abort.
    pub fn mul(&self, other: &Decimal) -> Decimal {
        Decimal {
            negative: self.negative != other.negative,
            limbs: Decimal::mul_magnitude(&self.limbs, &other.limbs),
            scale: self.scale.saturating_add(other.scale),
        }
        .normalized()
    }

    /// Comparison "by numeric value, so `1v5 = 1v50`" [7.4].
    pub fn compare(&self, other: &Decimal) -> Ordering {
        if self.is_zero() && other.is_zero() {
            return Ordering::Equal;
        }
        match (self.negative, other.negative) {
            (false, true) => return Ordering::Greater,
            (true, false) => return Ordering::Less,
            _ => {}
        }
        let scale = self.scale.max(other.scale);
        let a = self.with_scale_at_least(scale);
        let b = other.with_scale_at_least(scale);
        let magnitudes = Decimal::cmp_magnitude(&a.limbs, &b.limbs);
        if self.negative {
            magnitudes.reverse()
        } else {
            magnitudes
        }
    }

    /// Divide the magnitude by another, returning (quotient, remainder).
    ///
    /// Decimal long division: one digit of the quotient at a time, found by trial
    /// subtraction. See the note at the top of this file on why not Knuth D.
    fn divmod_magnitude(a: &[u64], b: &[u64]) -> (Vec<u64>, Vec<u64>) {
        debug_assert!(!b.is_empty(), "the caller checks for a zero divisor");
        if Decimal::cmp_magnitude(a, b) == Ordering::Less {
            return (Vec::new(), a.to_vec());
        }
        // Work in decimal digits, most significant first.
        let digits = Decimal::to_digits(a);
        let mut quotient: Vec<u8> = Vec::with_capacity(digits.len());
        let mut remainder: Vec<u64> = Vec::new();
        for d in digits {
            // remainder = remainder * 10 + d
            remainder = Decimal::shift_magnitude(&remainder, 1);
            remainder = Decimal::add_magnitude(&remainder, &[d as u64]);
            while remainder.last() == Some(&0) {
                remainder.pop();
            }
            let mut q = 0u8;
            while Decimal::cmp_magnitude(&remainder, b) != Ordering::Less {
                remainder = Decimal::sub_magnitude(&remainder, b);
                while remainder.last() == Some(&0) {
                    remainder.pop();
                }
                q += 1;
            }
            quotient.push(q);
        }
        (Decimal::from_decimal_digits(&quotient), remainder)
    }

    /// The magnitude as decimal digits, most significant first.
    fn to_digits(limbs: &[u64]) -> Vec<u8> {
        if limbs.is_empty() {
            return vec![0];
        }
        let mut s = String::new();
        for (i, limb) in limbs.iter().enumerate().rev() {
            if i == limbs.len() - 1 {
                s.push_str(&limb.to_string());
            } else {
                s.push_str(&format!("{limb:0>9}"));
            }
        }
        s.bytes().map(|b| b - b'0').collect()
    }

    fn from_decimal_digits(digits: &[u8]) -> Vec<u64> {
        let text: String = digits.iter().map(|d| (d + b'0') as char).collect();
        let mut limbs = Vec::new();
        let bytes = text.as_bytes();
        let mut end = bytes.len();
        while end > 0 {
            let start = end.saturating_sub(BASE_DIGITS as usize);
            let chunk = std::str::from_utf8(&bytes[start..end]).expect("digits");
            limbs.push(chunk.parse::<u64>().expect("nine digits"));
            end = start;
        }
        while limbs.last() == Some(&0) {
            limbs.pop();
        }
        limbs
    }

    /// Divide to exactly `scale` digits, rounding as `mode` says.
    ///
    /// Returns `None` for a zero divisor, which is `DivideByZero` [7.5]. The `bool` is
    /// whether anything was lost: the caller turns that into `LostPrecision` when the
    /// statement does not say `rounded` [7.4].
    pub fn divide(&self, other: &Decimal, scale: u32, mode: Rounding) -> Option<(Decimal, bool)> {
        if other.is_zero() {
            return None;
        }
        if self.is_zero() {
            return Some((
                Decimal {
                    negative: false,
                    limbs: Vec::new(),
                    scale,
                },
                false,
            ));
        }
        // (a / 10^as) / (b / 10^bs) at scale s  =  a * 10^(s + bs - as) / b
        let shift = scale as i64 + other.scale as i64 - self.scale as i64;
        let (numerator, denominator) = if shift >= 0 {
            (
                Decimal::shift_magnitude(&self.limbs, shift as u32),
                other.limbs.clone(),
            )
        } else {
            (
                self.limbs.clone(),
                Decimal::shift_magnitude(&other.limbs, (-shift) as u32),
            )
        };
        let (quotient, remainder) = Decimal::divmod_magnitude(&numerator, &denominator);
        let negative = self.negative != other.negative;
        let exact = remainder.is_empty();
        let rounded = Decimal::round_magnitude(quotient, &remainder, &denominator, negative, mode);
        Some((
            Decimal {
                negative,
                limbs: rounded,
                scale,
            }
            .normalized(),
            !exact,
        ))
    }

    /// Apply a rounding mode to a truncated quotient, given its remainder.
    fn round_magnitude(
        quotient: Vec<u64>,
        remainder: &[u64],
        divisor: &[u64],
        negative: bool,
        mode: Rounding,
    ) -> Vec<u64> {
        if remainder.is_empty() {
            return quotient;
        }
        // Compare 2 × remainder with the divisor to place the halfway point.
        let twice = Decimal::add_magnitude(remainder, remainder);
        let half = Decimal::cmp_magnitude(&twice, divisor);
        let round_away = match mode {
            Rounding::Down => false,
            Rounding::Up => true,
            Rounding::Floor => negative,
            Rounding::Ceiling => !negative,
            Rounding::HalfAway => half != Ordering::Less,
            Rounding::HalfEven => match half {
                Ordering::Greater => true,
                Ordering::Less => false,
                // A tie: away only if the last digit would otherwise be odd.
                Ordering::Equal => {
                    let last = quotient.first().copied().unwrap_or(0) % 10;
                    last % 2 == 1
                }
            },
        };
        if round_away {
            Decimal::add_magnitude(&quotient, &[1])
        } else {
            quotient
        }
    }

    /// Change the scale, rounding as `mode` says. "fills in zeros when `k` is larger"
    /// [7.4]. The `bool` is whether anything was lost.
    pub fn rescale(&self, scale: u32, mode: Rounding) -> (Decimal, bool) {
        if scale >= self.scale {
            return (self.with_scale_at_least(scale), false);
        }
        // Dividing by 1 at the lower scale does the rounding, with the same rules.
        let one = Decimal::from_i64(1);
        let (value, lost) = self.divide(&one, scale, mode).expect("1 is not zero");
        (value, lost)
    }

    /// The unscaled digits, with no sign and no point: the inverse of `from_digits`.
    ///
    /// `from_digits(d.unscaled_digits(), d.scale(), d.is_negative())` is `d` again. The
    /// artifact stores a `fixed` constant in exactly this form, so a folded constant and
    /// a literal reach the IR the same way [7.4].
    /// The magnitude in **base-10^18 limbs**, least significant first (ADR-007).
    ///
    /// The radix a *stored* `fixed` uses, and the one [8.4] prices by: "one unit per 18
    /// digits". `alm_core`'s own arithmetic is base 10^9 so that every limb product fits
    /// a `u64` — the ADR calls that a different thing, the unbounded intermediate — and
    /// this is where the two meet. Two 10^9 limbs make one 10^18 limb exactly, so the
    /// conversion is a repacking and not a base change.
    pub fn to_limbs18(&self) -> Vec<u64> {
        let mut out = Vec::with_capacity(self.limbs.len().div_ceil(2));
        for pair in self.limbs.chunks(2) {
            let low = pair[0];
            let high = pair.get(1).copied().unwrap_or(0);
            out.push(low + high * BASE);
        }
        out
    }

    /// The inverse of `to_limbs18`.
    ///
    /// A limb at or above 10^18 cannot come from `to_limbs18`; it is taken modulo the
    /// base rather than rejected, because the only caller is a runtime reading storage it
    /// wrote itself, and a `Result` there would be an error no program can produce.
    pub fn from_limbs18(limbs: &[u64], scale: u32, negative: bool) -> Decimal {
        let mut nine = Vec::with_capacity(limbs.len() * 2);
        for limb in limbs {
            nine.push(limb % BASE);
            nine.push((limb / BASE) % BASE);
        }
        Decimal {
            negative,
            limbs: nine,
            scale,
        }
        .normalized()
    }

    pub fn unscaled_digits(&self) -> String {
        let digits = Decimal::to_digits(&self.limbs);
        digits.iter().map(|d| (d + b'0') as char).collect()
    }

    /// The text of [9.2]: the decimal digits "with all its scale digits (`-1.50`,
    /// `0.00`, `7`)", with a leading `-` for a negative number.
    pub fn to_text(&self) -> String {
        let digits = Decimal::to_digits(&self.limbs);
        let mut text: String = digits.iter().map(|d| (d + b'0') as char).collect();
        if self.scale > 0 {
            // Pad so that there is at least one digit before the point.
            while text.len() <= self.scale as usize {
                text.insert(0, '0');
            }
            text.insert(text.len() - self.scale as usize, '.');
        }
        if self.negative {
            text.insert(0, '-');
        }
        text
    }

    /// The value as an `int`, or `None` if it does not fit or has a fractional part.
    pub fn to_i64(&self) -> Option<i64> {
        if self.scale > 0 {
            let (whole, lost) = self.rescale(0, Rounding::Down);
            if lost {
                return None;
            }
            return whole.to_i64();
        }
        // The accumulator is `i128` and the guard stops it growing across many limbs.
        // The bound is the largest *magnitude* an `i64` can hold, which is one greater
        // for a negative number because `i64::MIN` has no positive counterpart — and [2]
        // allows exactly that one over-max literal under `_`. The bound used to be
        // `u64::MAX`, which was safe (the `try_into` below rejects the rest) but said
        // nothing true about the range being tested.
        let limit = if self.negative {
            i64::MAX as i128 + 1
        } else {
            i64::MAX as i128
        };
        let mut value: i128 = 0;
        for limb in self.limbs.iter().rev() {
            value = value
                .checked_mul(BASE as i128)?
                .checked_add(*limb as i128)?;
            if value > limit {
                return None;
            }
        }
        if self.negative {
            (-value).try_into().ok()
        } else {
            value.try_into().ok()
        }
    }
}

impl std::fmt::Display for Decimal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_text())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(text: &str) -> Decimal {
        Decimal::parse(text).unwrap_or_else(|| panic!("{text:?} should parse"))
    }

    #[test]
    fn the_worked_examples_of_section_seven_four() {
        // "`0v10 + 0v20 = 0v30` exactly"
        assert_eq!(d("0.10").add(&d("0.20")).to_text(), "0.30");
        // "`6v00 / 2v00` is `3v0000`" — the scales add.
        let (q, lost) = d("6.00").divide(&d("2.00"), 4, Rounding::HalfAway).unwrap();
        assert_eq!(q.to_text(), "3.0000");
        assert!(!lost);
        // "`1v00 / 4v00` is `0v2500`"
        let (q, lost) = d("1.00").divide(&d("4.00"), 4, Rounding::HalfAway).unwrap();
        assert_eq!(q.to_text(), "0.2500");
        assert!(!lost);
        // "`1v00 / 3v00` raises `LostPrecision` without `rounded` and gives `0v3333`
        // with it" — the loss is reported, and the caller decides.
        let (q, lost) = d("1.00").divide(&d("3.00"), 4, Rounding::HalfAway).unwrap();
        assert_eq!(q.to_text(), "0.3333");
        assert!(lost, "the caller turns this into LostPrecision [7.4]");
        // "`divide(1v0, 8v0, 3)` is `0v125`"
        let (q, lost) = d("1.0").divide(&d("8.0"), 3, Rounding::HalfAway).unwrap();
        assert_eq!(q.to_text(), "0.125");
        assert!(!lost);
        // "`rescale(2v675, 2, RoundHalfEven)` is `2v68`"
        assert_eq!(
            d("2.675").rescale(2, Rounding::HalfEven).0.to_text(),
            "2.68"
        );
        // "`rescale(_2v5, 0, RoundFloor)` is `_3`"
        assert_eq!(d("-2.5").rescale(0, Rounding::Floor).0.to_text(), "-3");
        // "`divide(1v00, 3v00, 4, RoundHalfAway)` is `0v3333`"
        let (q, _) = d("1.00").divide(&d("3.00"), 4, Rounding::HalfAway).unwrap();
        assert_eq!(q.to_text(), "0.3333");
    }

    #[test]
    fn addition_and_subtraction_take_the_larger_scale() {
        assert_eq!(d("1.5").add(&d("2.25")).to_text(), "3.75");
        assert_eq!(d("1.5").add(&d("2.25")).scale(), 2);
        assert_eq!(d("1").add(&d("0.001")).to_text(), "1.001");
        assert_eq!(d("5").sub(&d("8")).to_text(), "-3");
        // A zero keeps the scale it was computed at, and [9.2] shows "all its scale
        // digits", so this is `0.0` rather than `0`.
        assert_eq!(d("0.1").sub(&d("0.1")).to_text(), "0.0");
        assert_eq!(d("1").sub(&d("1")).to_text(), "0");
        // Zero keeps the larger scale but prints as `0`, since the magnitude is empty.
        assert!(d("0.10").sub(&d("0.10")).is_zero());
    }

    #[test]
    fn multiplication_adds_the_scales() {
        assert_eq!(d("1.5").mul(&d("1.5")).to_text(), "2.25");
        assert_eq!(d("1.50").mul(&d("2.000")).scale(), 5);
        assert_eq!(d("1.50").mul(&d("2.000")).to_text(), "3.00000");
        assert_eq!(d("-2").mul(&d("3")).to_text(), "-6");
        assert_eq!(d("-2").mul(&d("-3")).to_text(), "6");
        assert_eq!(d("0").mul(&d("5")).to_text(), "0");
    }

    #[test]
    fn equality_is_by_value_so_derived_comparisons_agree_with_the_spec() {
        // [7.4]: "Comparison is by numeric value, so `1v5 = 1v50`." `==` must agree
        // with `compare`, or every `assert_eq!` and every container keyed by a value
        // disagrees with the language.
        assert_eq!(d("1.5"), d("1.50"));
        assert_eq!(d("0"), d("0.000"));
        assert_ne!(d("1.5"), d("1.51"));
        assert!(d("1.5") <= d("1.50"));
        assert!(d("1.5") < d("1.51"));
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let hash_of = |v: &Decimal| {
            let mut h = DefaultHasher::new();
            v.hash(&mut h);
            h.finish()
        };
        assert_eq!(hash_of(&d("1.5")), hash_of(&d("1.50")));
        assert_eq!(hash_of(&d("0")), hash_of(&d("0.00")));
    }

    #[test]
    fn comparison_is_by_value_not_by_scale() {
        // [7.4]: "Comparison is by numeric value, so `1v5 = 1v50`."
        assert_eq!(d("1.5").compare(&d("1.50")), Ordering::Equal);
        assert_eq!(d("1.5").compare(&d("1.51")), Ordering::Less);
        assert_eq!(d("-1.5").compare(&d("1.5")), Ordering::Less);
        assert_eq!(d("-1.5").compare(&d("-1.50")), Ordering::Equal);
        assert_eq!(d("-1").compare(&d("-2")), Ordering::Greater);
        assert_eq!(d("0").compare(&d("0.000")), Ordering::Equal);
        assert_eq!(
            d("0").compare(&d("-0")),
            Ordering::Equal,
            "there is no negative zero"
        );
    }

    #[test]
    fn every_rounding_mode_of_section_seven_four() {
        // The modes as [7.4] defines them, on the cases that tell them apart.
        let cases: &[(&str, u32, Rounding, &str)] = &[
            ("2.5", 0, Rounding::HalfAway, "3"),
            ("-2.5", 0, Rounding::HalfAway, "-3"),
            ("2.5", 0, Rounding::HalfEven, "2"),
            ("3.5", 0, Rounding::HalfEven, "4"),
            ("-2.5", 0, Rounding::HalfEven, "-2"),
            ("2.7", 0, Rounding::Down, "2"),
            ("-2.7", 0, Rounding::Down, "-2"),
            ("2.1", 0, Rounding::Up, "3"),
            ("-2.1", 0, Rounding::Up, "-3"),
            ("2.7", 0, Rounding::Floor, "2"),
            ("-2.1", 0, Rounding::Floor, "-3"),
            ("2.1", 0, Rounding::Ceiling, "3"),
            ("-2.7", 0, Rounding::Ceiling, "-2"),
            // A tie at a non-zero scale, and a non-tie that must not move.
            ("1.005", 2, Rounding::HalfAway, "1.01"),
            ("1.004", 2, Rounding::HalfAway, "1.00"),
            ("1.015", 2, Rounding::HalfEven, "1.02"),
            ("1.025", 2, Rounding::HalfEven, "1.02"),
        ];
        for (value, scale, mode, want) in cases {
            let (got, lost) = d(value).rescale(*scale, *mode);
            assert_eq!(
                got.to_text(),
                *want,
                "{value} at scale {scale} under {mode:?}"
            );
            assert!(lost, "{value} at scale {scale} loses digits");
        }
    }

    #[test]
    fn rescaling_upward_fills_in_zeros_and_loses_nothing() {
        // [7.4]: "`rescale` ... fills in zeros when `k` is larger."
        let (got, lost) = d("1.5").rescale(4, Rounding::Down);
        assert_eq!(got.to_text(), "1.5000");
        assert!(!lost);
        let (got, lost) = d("7").rescale(2, Rounding::Down);
        assert_eq!(got.to_text(), "7.00");
        assert!(!lost);
    }

    #[test]
    fn a_zero_divisor_is_reported_rather_than_panicking() {
        // [7.5]: `DivideByZero`. The caller raises it; the arithmetic says `None`.
        assert!(d("1").divide(&d("0"), 2, Rounding::HalfAway).is_none());
        assert!(d("0").divide(&d("0.00"), 2, Rounding::HalfAway).is_none());
    }

    #[test]
    fn precision_is_unbounded() {
        // [7.4]: "`p` may be any positive constant with no upper limit", and
        // intermediates are "exact however many digits they need". Forty digits is
        // past `i128`, so this fails for any fixed-width implementation.
        let big = d("1234567890123456789012345678901234567890");
        assert_eq!(big.digits(), 40);
        let squared = big.mul(&big);
        assert_eq!(
            squared.digits(),
            79,
            "a 40-digit square is 79 or 80 digits; this one is 79"
        );
        assert!(
            squared
                .to_text()
                .starts_with("1524157875323883675049535156256668194500")
        );
        // And the scales add without limit.
        let small = d("0.000000000000000000000000000000000000001");
        assert_eq!(small.scale(), 39);
        assert_eq!(small.mul(&small).scale(), 78);
    }

    #[test]
    fn the_number_text_rules_of_nine_two() {
        // "ASCII digits with an optional leading `-`, and for `fixed` a `.` as the
        // decimal point, with at least one digit on each side. There is no `+`, no
        // spaces, no exponent and no locale; empty text is a `FormatError`. Leading
        // zeros are accepted."
        assert_eq!(d("007").to_text(), "7");
        assert_eq!(d("-0.50").to_text(), "-0.50");
        assert_eq!(d("0.00").to_text(), "0.00", "a zero keeps its scale digits");
        for bad in [
            "", "-", "+1", " 1", "1 ", "1e5", ".5", "5.", "1.2.3", "1,5", "abc",
        ] {
            assert!(Decimal::parse(bad).is_none(), "{bad:?} must not parse");
        }
    }

    #[test]
    fn the_text_of_a_value_shows_all_its_scale_digits() {
        // [9.2] gives the examples: `-1.50`, `0.00`, `7`.
        assert_eq!(d("-1.50").to_text(), "-1.50");
        assert_eq!(d("0.00").to_text(), "0.00");
        assert_eq!(d("7").to_text(), "7");
    }

    #[test]
    fn conversion_to_and_from_int() {
        // [7.4]: "An `int` acts as a `fixed` of scale 0."
        assert_eq!(Decimal::from_i64(0).to_text(), "0");
        assert_eq!(Decimal::from_i64(-7).to_text(), "-7");
        assert_eq!(Decimal::from_i64(i64::MAX).to_text(), "9223372036854775807");
        // `i64::MIN` has no positive counterpart, which a naive `abs` would panic on.
        assert_eq!(
            Decimal::from_i64(i64::MIN).to_text(),
            "-9223372036854775808"
        );
        assert_eq!(Decimal::from_i64(i64::MIN).to_i64(), Some(i64::MIN));
        // One past the range in each direction, where the sign decides: the magnitude
        // 9223372036854775808 is `i64::MIN` when negative and out of range when not.
        assert_eq!(
            Decimal::parse("9223372036854775808").unwrap().to_i64(),
            None
        );
        assert_eq!(
            Decimal::parse("-9223372036854775808").unwrap().to_i64(),
            Some(i64::MIN)
        );
        assert_eq!(
            Decimal::parse("-9223372036854775809").unwrap().to_i64(),
            None
        );
        assert_eq!(Decimal::from_i64(i64::MAX).to_i64(), Some(i64::MAX));
        // A fractional part is not an `int`, and neither is something too large.
        assert_eq!(d("1.5").to_i64(), None);
        assert_eq!(d("1.0").to_i64(), Some(1), "a zero fraction is exact");
        assert_eq!(d("99999999999999999999999").to_i64(), None);
    }

    #[test]
    fn digit_counts_are_what_an_assignment_checks() {
        // [7.4]: `p` is the total digits, and "too many integer digits raises
        // `Overflow`", so both counts matter.
        assert_eq!(
            d("0").digits(),
            1,
            "zero needs one digit, so fixed(1,0) holds it"
        );
        // A value with no integer part has zero integer digits. Forcing a minimum of
        // one would make `fixed(2, 2)` reject `0v05`, which is what that type is for.
        assert_eq!(d("0.00").integer_digits(), 0);
        assert_eq!(d("0.05").integer_digits(), 0);
        assert_eq!(d("0.1").integer_digits(), 0);
        assert!(d("0.05").fits_integer_part(2, 2));
        assert!(d("0.99").fits_integer_part(2, 2));
        assert!(
            !d("1.05").fits_integer_part(2, 2),
            "1.05 needs three digits"
        );
        assert!(
            d("99999.99").fits_integer_part(7, 2),
            "the spec's fixed(7,2) example"
        );
        assert!(!d("999999.99").fits_integer_part(7, 2));
        assert_eq!(
            d("99999.99").digits(),
            7,
            "the fixed(7,2) of the spec's example"
        );
        assert_eq!(d("99999.99").integer_digits(), 5);
        assert_eq!(d("-123.4").digits(), 4, "the sign is not a digit");
        assert_eq!(d("1000000000").digits(), 10, "exactly one limb boundary");
        assert_eq!(d("999999999").digits(), 9);
    }

    #[test]
    fn a_fixed_literal_keeps_its_scale() {
        // The lexer hands over digits and a scale [2]: `12v50` is ("1250", 2).
        let v = Decimal::from_digits("1250", 2, false).unwrap();
        assert_eq!(v.to_text(), "12.50");
        assert_eq!(v.scale(), 2);
        // `0v05` is 0.05 with scale 2, and `5v0` is 5.0 with scale 1.
        assert_eq!(
            Decimal::from_digits("005", 2, false).unwrap().to_text(),
            "0.05"
        );
        assert_eq!(
            Decimal::from_digits("50", 1, false).unwrap().to_text(),
            "5.0"
        );
        assert!(Decimal::from_digits("", 0, false).is_none());
        assert!(Decimal::from_digits("12a", 0, false).is_none());
    }

    #[test]
    fn the_rounding_mode_names_are_the_ones_programs_write() {
        for mode in [
            Rounding::HalfAway,
            Rounding::HalfEven,
            Rounding::Down,
            Rounding::Up,
            Rounding::Floor,
            Rounding::Ceiling,
        ] {
            assert_eq!(Rounding::from_name(mode.name()), Some(mode));
        }
        assert_eq!(
            Rounding::from_name("RoundHalfUp"),
            None,
            "not a mode in [7.4]"
        );
    }

    #[test]
    fn division_across_many_limbs_is_exact_when_it_can_be() {
        // A quotient that spans several limbs, checked by multiplying back.
        let a = d("123456789012345678901234567890");
        let b = d("987654321");
        let (q, lost) = a.divide(&b, 0, Rounding::Down).unwrap();
        assert!(lost, "this division is not exact");
        // q * b <= a < (q + 1) * b
        assert!(q.mul(&b).compare(&a) != Ordering::Greater);
        assert!(q.add(&Decimal::from_i64(1)).mul(&b).compare(&a) == Ordering::Greater);
        // And an exact one loses nothing.
        let exact = b.mul(&d("1000000007"));
        let (q, lost) = exact.divide(&b, 0, Rounding::Down).unwrap();
        assert!(!lost);
        assert_eq!(q.to_text(), "1000000007");
    }

    #[test]
    fn arithmetic_at_the_limb_boundary() {
        // The magnitude is base 10^9, so these are where a carry, a borrow or a
        // normalisation mistake shows up.
        assert_eq!(d("999999999").add(&d("1")).to_text(), "1000000000");
        assert_eq!(d("1000000000").sub(&d("1")).to_text(), "999999999");
        assert_eq!(
            d("999999999").mul(&d("999999999")).to_text(),
            "999999998000000001"
        );
        assert_eq!(
            d("1000000000").mul(&d("1000000000")).to_text(),
            "1000000000000000000"
        );
        // A borrow that empties the top limb must leave no leading zero limb behind,
        // or a later comparison goes wrong.
        let a = d("1000000000000000000");
        let b = d("999999999999999999");
        assert_eq!(a.sub(&b).to_text(), "1");
        assert_eq!(a.sub(&b).compare(&d("1")), Ordering::Equal);
        assert_eq!(d("1000000000").sub(&d("1000000000")).to_text(), "0");
        assert!(d("1000000000").sub(&d("1000000000")).is_zero());
        // And division across the boundary.
        let (q, lost) = d("1000000000000000000")
            .divide(&d("1000000000"), 0, Rounding::Down)
            .unwrap();
        assert_eq!(q.to_text(), "1000000000");
        assert!(!lost);
    }

    #[test]
    fn the_arithmetic_is_self_consistent_over_many_values() {
        // No oracle exists in the repository (ADR-013), so the check is on identities
        // the operations must satisfy whatever the values: `(a - b) + b = a`, and
        // `(a div b) * b + r = a` for the division's own remainder.
        let mut state: u64 = 0x2545F4914F6CDD1D; // a fixed seed: the test is reproducible
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for case in 0..400 {
            let digits_a = 1 + (next() % 30) as usize;
            let digits_b = 1 + (next() % 12) as usize;
            let make = |n: usize, r: &mut dyn FnMut() -> u64| {
                let mut text = String::new();
                for _ in 0..n {
                    // Favour 0 and 9 so that carries and borrows are common.
                    let d = match r() % 5 {
                        0 => b'0',
                        1 => b'9',
                        _ => b'0' + (r() % 10) as u8,
                    };
                    text.push(d as char);
                }
                text
            };
            let a_digits = make(digits_a, &mut next);
            let b_digits = make(digits_b, &mut next);
            let scale_a = (next() % 8) as u32;
            let scale_b = (next() % 8) as u32;
            let a = Decimal::from_digits(&a_digits, scale_a, next() % 2 == 0).unwrap();
            let b = Decimal::from_digits(&b_digits, scale_b, next() % 2 == 0).unwrap();

            // (a - b) + b = a, exactly, whatever the scales.
            assert_eq!(
                a.sub(&b).add(&b).compare(&a),
                Ordering::Equal,
                "case {case}"
            );
            // a * b has the sum of the scales and the product of the magnitudes.
            let product = a.mul(&b);
            assert_eq!(product.scale(), scale_a + scale_b, "case {case}");
            if !b.is_zero() {
                let scale = scale_a + scale_b + 6;
                let (q, _) = a.divide(&b, scale, Rounding::Down).unwrap();
                let abs = |v: &Decimal| {
                    if v.is_negative() {
                        v.negated()
                    } else {
                        v.clone()
                    }
                };
                // Truncating toward zero never overshoots: |q * b| <= |a|.
                assert!(
                    abs(&q.mul(&b)).compare(&abs(&a)).is_le(),
                    "case {case}: |{q} * {b}| exceeds |{a}|"
                );
                // And the quotient is within one unit in its last place:
                // |a - q * b| <= |b| * 10^-scale.
                let ulp = Decimal::from_digits("1", scale, false).unwrap();
                assert!(
                    abs(&a.sub(&q.mul(&b))).compare(&abs(&b).mul(&ulp)).is_le(),
                    "case {case}: {a} / {b} at scale {scale} gave {q}, which is too far off"
                );
            }
            // Multiplying by one changes nothing but the scale.
            assert_eq!(
                a.mul(&Decimal::from_i64(1)).compare(&a),
                Ordering::Equal,
                "case {case}"
            );
        }
    }

    #[test]
    fn dividing_by_an_int_keeps_the_dividends_scale() {
        // [7.4]: "dividing by an `int` keeps the dividend's scale."
        let (q, _) = d("7.50")
            .divide(&Decimal::from_i64(2), 2, Rounding::HalfAway)
            .unwrap();
        assert_eq!(q.to_text(), "3.75");
    }

    /// Two 10^9 limbs make one 10^18 limb, so the repacking is exact both ways
    /// (ADR-007). The round trip is the property that matters: the runtime stores the
    /// 10^18 form and `alm-core` computes in the 10^9 one, so a value that did not
    /// survive the trip would be a value the runtime quietly changed.
    #[test]
    fn the_limb_repacking_is_exact_both_ways() {
        for text in [
            "0",
            "1",
            "-1",
            "999999999",
            "1000000000",
            "999999999999999999",
            "1000000000000000000",
            "123456789012345678901234567890",
            "-0.000000000000000000001",
            "12.50",
        ] {
            let d = Decimal::parse(text).expect("a number");
            let back = Decimal::from_limbs18(&d.to_limbs18(), d.scale(), d.is_negative());
            assert_eq!(back, d, "{text} did not survive the round trip");
            assert_eq!(back.to_text(), d.to_text(), "{text} changed its text");
        }
    }

    /// One limb per 18 digits, which is what [8.4] charges by.
    #[test]
    fn a_limb_holds_eighteen_digits() {
        let one = Decimal::parse("999999999999999999").expect("18 nines");
        assert_eq!(one.to_limbs18().len(), 1);
        let two = Decimal::parse("1000000000000000000").expect("19 digits");
        assert_eq!(two.to_limbs18().len(), 2);
        assert_eq!(Decimal::zero().to_limbs18().len(), 0);
    }
}
