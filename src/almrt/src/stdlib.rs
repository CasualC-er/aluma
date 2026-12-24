//! `std`'s procedures that the runtime supplies, other than I/O (`abi.md` §12).
//!
//! Every one is an ordinary Alúma procedure implemented in the host language: `%out`
//! first, then a pointer per argument, and an `i32` status out (§5). Generated code
//! cannot tell them from compiled ones, which is the point — `almc0` lowers a call to
//! one exactly as it lowers any other call.

use alm_core::abi;

use crate::{raise, text};

/// `len(a)`: the length of any array [9].
///
/// One load, from the word the object's prefix puts immediately before the payload —
/// which is why it is there (§11). `nil` has no length: [7.5] makes reaching through a
/// `nil` reference `NilReference`, and asking a reference that names nothing how long it
/// is is exactly that.
///
/// # Safety
/// `array` is a place holding a `ref array` or a `tap array`.
#[unsafe(export_name = "alm.std.len")]
pub unsafe extern "C" fn len(out: *mut i64, array: *const *const u8) -> i32 {
    let object = unsafe { array.read() };
    if object.is_null() {
        raise(alm_core::Predefined::NilReference);
        return abi::status::RAISED;
    }
    unsafe {
        out.write(
            object
                .offset(abi::object::LENGTH as isize)
                .cast::<i64>()
                .read(),
        )
    };
    abi::status::OK
}

/// `ord(c)`: a code point as an `int` [9]. Total, and never raises.
///
/// # Safety
/// `c` is a place holding a `char`.
#[unsafe(export_name = "alm.std.ord")]
pub unsafe extern "C" fn ord(out: *mut i64, c: *const u32) -> i32 {
    unsafe { out.write(i64::from(c.read())) };
    abi::status::OK
}

/// `chr(n)`: an `int` as a code point, or `InvalidCharacter` [9].
///
/// A `char` is a Unicode code point [7.3], so the surrogate range and anything above
/// U+10FFFF are refused here rather than stored and found later: the read side assumes
/// every stored `char` is one.
///
/// # Safety
/// `n` is a place holding an `int`.
#[unsafe(export_name = "alm.std.chr")]
pub unsafe extern "C" fn chr(out: *mut u32, n: *const i64) -> i32 {
    let v = unsafe { n.read() };
    match u32::try_from(v).ok().and_then(char::from_u32) {
        Some(c) => {
            unsafe { out.write(c as u32) };
            abi::status::OK
        }
        None => {
            raise(alm_core::Predefined::InvalidCharacter);
            abi::status::RAISED
        }
    }
}

/// 64-bit FNV-1a with the top bit cleared [9].
///
/// Spelled out rather than taken from a crate because [9] fixes the answer: "the same on
/// every run and in every implementation". The offset basis and the prime are the
/// published ones; the top bit is cleared so the result is a non-negative `int` [7.3].
fn fnv1a(bytes: &[u8]) -> i64 {
    // The published 64-bit basis and prime. Grouped in threes and fours so the prime's
    // *width* is visible: 0x100000001b3 is eleven hex digits, and writing it in fours
    // invites a twelfth, which is a different function that still looks plausible and
    // whose wrongness only a known-answer test finds. It cost one here.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    (h & 0x7fff_ffff_ffff_ffff) as i64
}

/// `hashInt(n)` [9]: FNV-1a over the 8 bytes of `n`, most significant first.
///
/// # Safety
/// `n` is a place holding an `int`.
#[unsafe(export_name = "alm.std.hashInt")]
pub unsafe extern "C" fn hash_int(out: *mut i64, n: *const i64) -> i32 {
    let v = unsafe { n.read() };
    unsafe { out.write(fnv1a(&v.to_be_bytes())) };
    abi::status::OK
}

/// `hashString(s)` [9]: FNV-1a over the UTF-8 bytes of `s`.
///
/// # Safety
/// `s` is a place holding a `ref array of char`.
#[unsafe(export_name = "alm.std.hashString")]
pub unsafe extern "C" fn hash_string(out: *mut i64, s: *const *const u8) -> i32 {
    let text = match unsafe { text::text_or_raise(s.read()) } {
        Ok(t) => t,
        Err(status) => return status,
    };
    unsafe { out.write(fnv1a(text.as_bytes())) };
    abi::status::OK
}

/// `assert(c)`: `AssertFailed` when `c` is false [9].
///
/// The report "shows the source text of `c`" and nothing here arranges that: the frame's
/// site is the argument's own expression, stored by the caller before the call, and the
/// report reads it from the frame (abi §3).
///
/// # Safety
/// `c` is a place holding a `bool`.
#[unsafe(export_name = "alm.std.assert")]
pub unsafe extern "C" fn assert_(_out: *mut u8, c: *const u8) -> i32 {
    if unsafe { c.read() } == 0 {
        raise(alm_core::Predefined::AssertFailed);
        return abi::status::RAISED;
    }
    abi::status::OK
}

/// [9.5]'s bit and wrap operations, every one `int` to `int` and none of them raising
/// `Overflow`: "they never overflow", "they never raise `Overflow`".
macro_rules! two {
    ($symbol:literal, $rust:ident, $f:expr) => {
        /// # Safety
        /// `a` and `b` are places holding `int`s.
        #[unsafe(export_name = $symbol)]
        pub unsafe extern "C" fn $rust(out: *mut i64, a: *const i64, b: *const i64) -> i32 {
            let f: fn(i64, i64) -> i64 = $f;
            unsafe { out.write(f(a.read(), b.read())) };
            abi::status::OK
        }
    };
}

two!("alm.std.band", band, |a, b| a & b);
two!("alm.std.bor", bor, |a, b| a | b);
two!("alm.std.bxor", bxor, |a, b| a ^ b);
two!("alm.std.wrapAdd", wrap_add, i64::wrapping_add);
two!("alm.std.wrapSub", wrap_sub, i64::wrapping_sub);
two!("alm.std.wrapMul", wrap_mul, i64::wrapping_mul);

/// `bnot(a)` [9.5].
///
/// # Safety
/// `a` is a place holding an `int`.
#[unsafe(export_name = "alm.std.bnot")]
pub unsafe extern "C" fn bnot(out: *mut i64, a: *const i64) -> i32 {
    unsafe { out.write(!a.read()) };
    abi::status::OK
}

/// The shifts and rotates, which do raise: [9.5] says `n` "must not be negative
/// (`NegativeSize`)".
///
/// `shl` and `shr` lose the bits shifted out and saturate past 64 — "a shift by 64 or
/// more gives 0 (`shl`), or 0 or -1 by the sign (`shr`)" — while the rotates take the
/// count modulo 64. Two different rules for the same kind of operand, so they are
/// written out rather than shared.
macro_rules! shifty {
    ($symbol:literal, $rust:ident, $f:expr) => {
        /// # Safety
        /// `a` and `n` are places holding `int`s.
        #[unsafe(export_name = $symbol)]
        pub unsafe extern "C" fn $rust(out: *mut i64, a: *const i64, n: *const i64) -> i32 {
            let count = unsafe { n.read() };
            if count < 0 {
                raise(alm_core::Predefined::NegativeSize);
                return abi::status::RAISED;
            }
            let f: fn(i64, i64) -> i64 = $f;
            unsafe { out.write(f(a.read(), count)) };
            abi::status::OK
        }
    };
}

shifty!("alm.std.shl", shl, |a, n| if n >= 64 {
    0
} else {
    ((a as u64) << n) as i64
});
shifty!("alm.std.shr", shr, |a, n| if n >= 64 {
    // Sign extension all the way: 0 for a non-negative value, -1 for a negative one.
    a >> 63
} else {
    a >> n
});
shifty!(
    "alm.std.rotl",
    rotl,
    |a, n| (a as u64).rotate_left((n % 64) as u32) as i64
);
shifty!(
    "alm.std.rotr",
    rotr,
    |a, n| (a as u64).rotate_right((n % 64) as u32) as i64
);

/// `gcd(a, b)` [9.5]: "the non-negative greatest common divisor of two `int`s, with
/// `gcd(0, 0) = 0`".
///
/// On unsigned magnitudes, because `gcd(i64::MIN, 0)` is 2^63 and has no `i64` — it is
/// `Overflow`, which is what an `int` result outside the range is everywhere else [7.3].
///
/// # Safety
/// `a` and `b` are places holding `int`s.
#[unsafe(export_name = "alm.std.gcd")]
pub unsafe extern "C" fn gcd(out: *mut i64, a: *const i64, b: *const i64) -> i32 {
    let (mut x, mut y) = unsafe { (a.read().unsigned_abs(), b.read().unsigned_abs()) };
    while y != 0 {
        let t = x % y;
        x = y;
        y = t;
    }
    match i64::try_from(x) {
        Ok(v) => {
            unsafe { out.write(v) };
            abi::status::OK
        }
        Err(_) => {
            raise(alm_core::Predefined::Overflow);
            abi::status::RAISED
        }
    }
}

/// Answer a freshly allocated `String` through `%out`, or fail.
///
/// `text::new` answers null having raised `OutOfMemory` [8.5], so the status follows the
/// pointer: the caller then owns the object, which is why the slot it goes into is an
/// owning one and the frame releases it on the way out [7.6].
///
/// # Safety
/// `out` is the caller's place for a `ref array of char`.
unsafe fn answer_string(out: *mut *mut u8, made: &str) -> i32 {
    let object = text::new(made);
    if object.is_null() {
        return abi::status::RAISED;
    }
    unsafe { out.write(object) };
    abi::status::OK
}

/// `intStr(n)`: the decimal text of an `int`, with a leading `-` if negative [9.2].
///
/// # Safety
/// `n` is a place holding an `int`.
#[unsafe(export_name = "alm.std.intStr")]
pub unsafe extern "C" fn int_str(out: *mut *mut u8, n: *const i64) -> i32 {
    let v = unsafe { n.read() };
    // Rust's own formatting is the same text [9.2] describes — ASCII digits, a leading
    // `-`, no `+`, no separators — and `i64::MIN` has no positive magnitude to format,
    // which is the case a hand-rolled loop gets wrong.
    unsafe { answer_string(out, &v.to_string()) }
}

/// `charStr(c)`: a one-character string [9.2].
///
/// # Safety
/// `c` is a place holding a `char`.
#[unsafe(export_name = "alm.std.charStr")]
pub unsafe extern "C" fn char_str(out: *mut *mut u8, c: *const u32) -> i32 {
    let point = unsafe { c.read() };
    let Some(ch) = char::from_u32(point) else {
        // Unreachable from a program: `chr` refuses anything that is not a code point.
        raise(alm_core::Predefined::InvalidCharacter);
        return abi::status::RAISED;
    };
    unsafe { answer_string(out, &ch.to_string()) }
}

/// `strInt(s)`: "the `int` written in `s`, or `FormatError`; `Overflow` if it is out of
/// range" [9.2].
///
/// [9.2]'s number text exactly: ASCII digits with an optional leading `-`, leading zeros
/// accepted, and "no `+`, no spaces, no exponent and no locale; empty text is a
/// `FormatError`". Rust's own parser accepts a leading `+`, so the text is checked here
/// before it is parsed rather than after.
///
/// # Safety
/// `s` is a place holding a `ref array of char`.
#[unsafe(export_name = "alm.std.strInt")]
pub unsafe extern "C" fn str_int(out: *mut i64, s: *const *const u8) -> i32 {
    let text = match unsafe { text::text_or_raise(s.read()) } {
        Ok(t) => t,
        Err(status) => return status,
    };
    let digits = text.strip_prefix('-').unwrap_or(&text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        raise(alm_core::Predefined::FormatError);
        return abi::status::RAISED;
    }
    match text.parse::<i64>() {
        Ok(v) => {
            unsafe { out.write(v) };
            abi::status::OK
        }
        // Well-formed text and no `i64` to hold it: [9.2] makes that `Overflow`, not a
        // format error.
        Err(_) => {
            raise(alm_core::Predefined::Overflow);
            abi::status::RAISED
        }
    }
}

/// The command line, kept by `main` for `args()` [9.1].
///
/// A pointer and a count rather than a `Vec<String>`: decoding happens in `args` so that
/// an argument which is not valid UTF-8 raises `BadEncoding` *to the program*, in the
/// round that asked for it, rather than at start-up where there is no task to raise in.
struct Arguments {
    count: std::sync::atomic::AtomicI32,
    vector: std::sync::atomic::AtomicPtr<*const u8>,
}
static ARGUMENTS: Arguments = Arguments {
    count: std::sync::atomic::AtomicI32::new(0),
    vector: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
};

/// Record the C runtime's `argc` and `argv`. Called once, from `main`.
pub(crate) fn keep_arguments(argc: i32, argv: *const *const u8) {
    use std::sync::atomic::Ordering;
    ARGUMENTS.count.store(argc, Ordering::Relaxed);
    ARGUMENTS.vector.store(argv.cast_mut(), Ordering::Relaxed);
}

/// The descriptor `args()`'s result is allocated against: `ref array of String`.
///
/// Kind 2, because every element owns the string it holds, so releasing the array
/// releases the strings (abi §13). One row describes the element, and the element is
/// one word -- the array of code points it points at is counted when *it* is allocated.
fn arguments_type() -> *const crate::TypeDesc {
    use std::sync::OnceLock;
    struct Shared<T>(T);
    // Sound for the same reason the program's own descriptors are: these are immutable
    // program data, written once and read thereafter.
    unsafe impl<T> Sync for Shared<T> {}
    unsafe impl<T> Send for Shared<T> {}
    static ROW: OnceLock<Shared<[crate::Member; 1]>> = OnceLock::new();
    static TYPE: OnceLock<Shared<crate::TypeDesc>> = OnceLock::new();
    // A `OnceLock` rather than a `static`, because the element row names the `String`
    // descriptor, which is a function and not a constant.
    let row = ROW.get_or_init(|| {
        Shared([crate::Member {
            word: 0,
            kind: abi::SlotKind::Owns as i32,
            ty: crate::text::string_type(),
        }])
    });
    &TYPE
        .get_or_init(|| {
            Shared(crate::TypeDesc {
                kind: 2,
                element_bytes: abi::WORD as i32,
                units: 1,
                count: 1,
                members: row.0.as_ptr(),
            })
        })
        .0
}

/// `args()`: "the command-line arguments as a `ref array of String`, not including the
/// program name. Each task gets its own copy" [9.1].
///
/// A fresh array every call, which is what "its own copy" asks for: the result is an
/// owning place, so the caller releases it at the end of the statement (A-011) and two
/// tasks can never be handed the same object. Caching one and handing it out twice would
/// make the second release a double free.
///
/// # Safety
/// `out` is the caller's place for a `ref array of `ref array of char``.
#[unsafe(export_name = "alm.std.args")]
pub unsafe extern "C" fn args(out: *mut *mut u8) -> i32 {
    use std::sync::atomic::Ordering;
    let argc = ARGUMENTS.count.load(Ordering::Relaxed);
    let argv = ARGUMENTS.vector.load(Ordering::Relaxed);
    // "not including the program name": `argv[0]`. A zero `argc` is possible -- a
    // program can be exec'd with none at all -- and then there is nothing to skip.
    let n = i64::from(argc.max(1) - 1);

    // Decoded before the array is allocated, so that `BadEncoding` leaves nothing
    // half-built for the caller to own: `out` is written only on the way to `OK`.
    let mut decoded: Vec<String> = Vec::with_capacity(n as usize);
    for i in 0..n {
        // Sound: `argv` is the C runtime's own vector, `argc + 1` long with a null last,
        // and `i + 1` is within `argc`.
        let item = unsafe { argv.add(i as usize + 1).read() };
        if item.is_null() {
            break;
        }
        let bytes = unsafe { std::ffi::CStr::from_ptr(item.cast()) }.to_bytes();
        match text::decode(bytes) {
            Ok(t) => decoded.push(t),
            Err(status) => return status,
        }
    }

    let array = unsafe { crate::alm_new(arguments_type(), decoded.len() as i64) };
    if array.is_null() {
        return abi::status::RAISED;
    }
    for (i, item) in decoded.iter().enumerate() {
        let object = text::new(item);
        if object.is_null() {
            // `OutOfMemory` is already raised. The array and the strings already in it
            // are released, because nothing else holds them: `out` has not been written,
            // so the caller has no place that would.
            let mut place = array;
            unsafe { crate::alm_release(&mut place, arguments_type()) };
            return abi::status::RAISED;
        }
        unsafe {
            array
                .add(i * abi::WORD as usize)
                .cast::<*mut u8>()
                .write(object)
        };
    }
    unsafe { out.write(array) };
    abi::status::OK
}

/// `readLine()`: "the next line of standard input as a `String`, without its terminator
/// (`\n` or `\r\n`), or `nil` at end of input" [9.2].
///
/// # Safety
/// `out` is the caller's place for a `ref array of char`.
#[unsafe(export_name = "alm.std.readLine")]
pub unsafe extern "C" fn read_line(out: *mut *mut u8) -> i32 {
    // A read is a block, and a block ends the round: [8.3] has input "take effect only at
    // round boundaries", with "a task blocked on one resumes in the first round that
    // starts after its result is available". So the boundary is crossed *before* the
    // bytes are read, which also flushes a prompt written in this round -- it would
    // otherwise sit in the buffer until the boundary, which is after the read.
    // Interactive use is the only thing that notices, and it notices completely.
    //
    // With one task the three events of a real boundary -- this task blocking, the input
    // taking effect at step 9, and the task becoming runnable again at step 10 -- collapse
    // into one crossing, because there is nobody else to run in between.
    crate::park();
    // Bytes, not a Rust `String`: `read_line` on a `String` fails with an I/O error on
    // invalid UTF-8, and [7.5] names that case `BadEncoding` -- "bytes read as text are
    // not valid UTF-8" -- not `IOError`. The two are told apart only by reading the
    // bytes first and decoding them here, at the boundary [9.2] puts the encoding at.
    let mut bytes = Vec::new();
    match std::io::BufRead::read_until(&mut std::io::stdin().lock(), b'\n', &mut bytes) {
        // End of input: `nil`, which is how a program sees it — there is no separate
        // end-of-file test [9.2].
        Ok(0) => {
            unsafe { out.write(std::ptr::null_mut()) };
            abi::status::OK
        }
        Ok(_) => {
            // "without its terminator (`\n` or `\r\n`)": the `\r` goes only when it is
            // there, so a lone `\r` inside the line survives. Trimmed as bytes, which is
            // the same cut -- neither terminator can be part of a multi-byte sequence.
            if bytes.last() == Some(&b'\n') {
                bytes.pop();
                if bytes.last() == Some(&b'\r') {
                    bytes.pop();
                }
            }
            let line = match text::decode(&bytes) {
                Ok(t) => t,
                Err(status) => return status,
            };
            unsafe { answer_string(out, &line) }
        }
        // [9.2] gives no exception of its own for a failing read of standard input, and
        // [7.5] makes `IOError` "any other file or stream failure".
        Err(_) => {
            raise(alm_core::Predefined::IOError);
            abi::status::RAISED
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `args()` answers the command line without the program name, as a fresh array each
    /// call [9.1].
    ///
    /// The argument vector is built here the way the C runtime builds one -- an array of
    /// null-terminated pointers with a null last -- because that is what `main` is handed
    /// and what `keep_arguments` records. Two calls must give two objects: the result is
    /// an owning place, so one object handed out twice would be released twice.
    #[test]
    fn args_skips_the_program_name_and_copies_each_time() {
        let _held = crate::tests::alone();
        crate::task().limit = 1 << 20;
        crate::task().inflight = -1;

        let items = [c"program", c"alpha", c"beta"];
        let vector: Vec<*const u8> = items
            .iter()
            .map(|c| c.as_ptr().cast::<u8>())
            .chain(std::iter::once(std::ptr::null()))
            .collect();
        keep_arguments(3, vector.as_ptr());

        let mut first: *mut u8 = std::ptr::null_mut();
        assert_eq!(unsafe { args(&mut first) }, abi::status::OK);
        assert!(!first.is_null());
        let length = unsafe { first.sub(16).cast::<i64>().read() };
        assert_eq!(length, 2, "the program name is not one of them");
        let texts: Vec<String> = (0..length as usize)
            .map(|i| {
                let item = unsafe { first.add(i * abi::WORD as usize).cast::<*mut u8>().read() };
                unsafe { text::read(item) }.expect("valid code points")
            })
            .collect();
        assert_eq!(texts, ["alpha", "beta"]);

        let mut second: *mut u8 = std::ptr::null_mut();
        assert_eq!(unsafe { args(&mut second) }, abi::status::OK);
        assert_ne!(first, second, "each call is its own copy");

        // Releasing the array releases the strings in it, which is the kind-2 walk.
        unsafe { crate::alm_release(&mut first, arguments_type()) };
        unsafe { crate::alm_release(&mut second, arguments_type()) };
    }

    /// [9] fixes the answer — "the same on every run and in every implementation: 64-bit
    /// FNV-1a ... with the top bit cleared" — so the test is the answer and not a
    /// property.
    ///
    /// These were computed independently of this code. The first version of `fnv1a` used
    /// a prime with one hex digit too many, which produced plausible-looking numbers for
    /// every input and is invisible to any test that is not a known answer.
    #[test]
    fn the_hashes_are_the_published_fnv1a() {
        // Eight zero bytes, which is `hashInt(0)`: "over the 8 bytes of `n`, most
        // significant first".
        assert_eq!(fnv1a(&0i64.to_be_bytes()), 2_938_590_176_187_398_597);
        assert_eq!(fnv1a(b"hello"), 2_607_821_981_565_500_683);
        // Raw FNV-1a of "hello" is 0xa430d84680aabd0b; clearing the top bit is what makes
        // the result the non-negative `int` [9] asks for.
        assert_eq!(
            fnv1a(b"hello") as u64,
            0xa430_d846_80aa_bd0b & 0x7fff_ffff_ffff_ffff
        );
        // The empty string hashes to the basis with the top bit cleared, which is the one
        // case that checks the basis on its own.
        assert_eq!(
            fnv1a(b"") as u64,
            0xcbf2_9ce4_8422_2325 & 0x7fff_ffff_ffff_ffff
        );
    }
}
