//! Text and the standard streams [9.2], and `std`'s I/O procedures (`abi.md` §12).
//!
//! A string is `ref array of char` and a `char` is a 32-bit code point [7.3], so the
//! heap holds code points and **the encoding happens at the edges** [9.2]. That is why
//! there is no UTF-8 anywhere above this file.

use std::cell::UnsafeCell;
use std::io::Write;

use alm_core::abi;

/// Output buffered until a round boundary [8.3].
///
/// Not line-buffered and not unbuffered: [8.3] makes the boundary the point at which a
/// task's output becomes visible, so that two tasks writing in one round cannot
/// interleave within it. With one task that is not yet observable, but the buffer is
/// where the guarantee will live, so it is here from the start.
struct Buffer(UnsafeCell<Vec<u8>>);
unsafe impl Sync for Buffer {}
static OUT: Buffer = Buffer(UnsafeCell::new(Vec::new()));
static ERR: Buffer = Buffer(UnsafeCell::new(Vec::new()));

#[allow(clippy::mut_from_ref)]
fn buffer(err: bool) -> &'static mut Vec<u8> {
    // Sound by the single-thread invariant of the sequential runtime.
    unsafe { &mut *if err { ERR.0.get() } else { OUT.0.get() } }
}

/// Write both buffers out. Called at a round boundary and before the program exits.
pub fn flush() {
    let out = buffer(false);
    if !out.is_empty() {
        let _ = std::io::stdout().write_all(out);
        let _ = std::io::stdout().flush();
        out.clear();
    }
    let err = buffer(true);
    if !err.is_empty() {
        let _ = std::io::stderr().write_all(err);
        let _ = std::io::stderr().flush();
        err.clear();
    }
}

/// The code points of a string object, as a Rust `String`, or `None` if one of them is
/// not a Unicode code point.
///
/// `None` is [7.5]'s `BadEncoding`: "text written contains a value that is not a Unicode
/// code point". `chr` already refuses anything that is not one, with `InvalidCharacter`,
/// so a program has no way to build such a string today -- but this is the encoding
/// boundary [9.2] puts the check at, and the boundary is the place that cannot assume
/// the check happened somewhere else. Substituting U+FFFD, which is what this did, turns
/// a value the program should hear about into output that merely looks wrong.
///
/// `nil` reads as empty rather than raising: a `String` parameter that is `nil` is a
/// reference that names nothing, and [9.2]'s `write` has nothing to write. (`NilReference`
/// is for reaching *through* a reference [7.5], which this is not.)
///
/// # Safety
/// `s` is a `ref array of char` as `abi.md` §11 lays one out, or null.
pub(crate) unsafe fn read(s: *const u8) -> Option<String> {
    if s.is_null() {
        return Some(String::new());
    }
    let length = unsafe { s.sub(abi::object::PREFIX as usize).cast::<i64>().read() };
    let mut text = String::with_capacity(length as usize);
    for i in 0..length {
        let point = unsafe { s.cast::<u32>().add(i as usize).read() };
        text.push(char::from_u32(point)?);
    }
    Some(text)
}

/// A string object's code points as text, or `BadEncoding` raised and a `RAISED` status.
///
/// # Safety
/// As `read`.
pub(crate) unsafe fn text_or_raise(s: *const u8) -> Result<String, i32> {
    match unsafe { read(s) } {
        Some(t) => Ok(t),
        None => {
            crate::raise(alm_core::Predefined::BadEncoding);
            Err(abi::status::RAISED)
        }
    }
}

/// Decode bytes that arrived from outside as text, or raise `BadEncoding` [7.5], [9.2].
///
/// The one place bytes become text: standard input, the command line, and later file
/// reads all come through here, so "bytes read as text are not valid UTF-8" is answered
/// once rather than per caller.
pub(crate) fn decode(bytes: &[u8]) -> Result<String, i32> {
    match std::str::from_utf8(bytes) {
        Ok(t) => Ok(t.to_owned()),
        Err(_) => {
            crate::raise(alm_core::Predefined::BadEncoding);
            Err(abi::status::RAISED)
        }
    }
}

/// The descriptor of a `String`: `ref array of char`, four bytes an element [7.3].
///
/// Built here rather than taken from the program, because a string the *runtime* makes —
/// `intStr`, `readLine` — has no site in the program whose type could be read. It
/// describes the same shape `almbe` emits for `ref array of char`, which is what lets a
/// program release one it never allocated.
struct Shared<T>(T);
unsafe impl<T> Sync for Shared<T> {}
static STRING: Shared<crate::TypeDesc> = Shared(crate::TypeDesc {
    // Kind 0: a `char` holds no references, so a release frees the object and walks
    // nothing.
    kind: 0,
    element_bytes: 4,
    units: 0,
    count: 0,
    members: std::ptr::null(),
});

/// The descriptor every runtime-made string is allocated and released against.
pub(crate) fn string_type() -> *const crate::TypeDesc {
    &STRING.0
}

/// Allocate a `String` holding `text`'s code points [9.2].
///
/// Null when the allocation would pass the memory limit, `OutOfMemory` already raised:
/// `alm_new`'s result is the object and it has no status to return (abi §11).
pub(crate) fn new(text: &str) -> *mut u8 {
    let points: Vec<u32> = text.chars().map(|c| c as u32).collect();
    // Sound: `string_type()` is a constant of exactly this shape and the length is the
    // count of code points, which is what [9.2] makes the length of a string.
    let object = unsafe { crate::alm_new(string_type(), points.len() as i64) };
    if object.is_null() {
        return object;
    }
    for (i, point) in points.iter().enumerate() {
        unsafe { object.cast::<u32>().add(i).write(*point) };
    }
    object
}

/// `write(text)`, `writeLine(text)`, and the two error-stream forms [9.2].
///
/// Each is an ordinary Alúma procedure implemented in the host language (`abi.md` §12):
/// a status out, the result through `%out` — which is null here, since none has a
/// result — and every argument a pointer.
macro_rules! writer {
    ($symbol:literal, $rust:ident, $err:expr, $newline:expr) => {
        /// # Safety
        /// `text` is a place holding a `ref array of char`, as `abi.md` §5 and §11
        /// lay one out.
        #[unsafe(export_name = $symbol)]
        pub unsafe extern "C" fn $rust(_out: *mut u8, text: *const *const u8) -> i32 {
            // One dereference, because `abi.md` §5 makes every argument a pointer to a
            // *place* and not the value: [7.2] gives a variable argument true aliasing,
            // so the callee is handed the caller's storage. A runtime procedure is an
            // ordinary procedure (§12) and pays the same price.
            let s = match unsafe { text_or_raise(text.read()) } {
                Ok(s) => s,
                Err(status) => return status,
            };
            let buffer = buffer($err);
            buffer.extend_from_slice(s.as_bytes());
            if $newline {
                buffer.push(b'\n');
            }
            abi::status::OK
        }
    };
}

writer!("alm.std.write", write, false, false);
writer!("alm.std.writeLine", write_line, false, true);
writer!("alm.std.writeErr", write_err, true, false);
writer!("alm.std.writeErrLine", write_err_line, true, true);

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> std::sync::MutexGuard<'static, ()> {
        let held = crate::tests::alone();
        crate::task().limit = 1 << 20;
        crate::task().inflight = -1;
        held
    }

    /// "Bytes read as text are not valid UTF-8" is `BadEncoding` [7.5], not `IOError`.
    ///
    /// The distinction is the whole point of decoding here rather than letting Rust's
    /// `read_line` fail: that answers one `io::Error` for a disconnected pipe and for a
    /// stray `0x80`, and only one of those is the program's business.
    #[test]
    fn bytes_that_are_not_utf8_are_bad_encoding() {
        let _held = ready();
        assert_eq!(decode(b"ok").as_deref(), Ok("ok"));
        // A continuation byte with nothing to continue.
        assert!(decode(&[0x61, 0x80, 0x62]).is_err());
        assert_eq!(
            crate::task().inflight,
            alm_core::Predefined::BadEncoding.index() as i32
        );
    }

    /// And the other half of [7.5]'s sentence: "text written contains a value that is
    /// not a Unicode code point".
    ///
    /// `chr` refuses a surrogate with `InvalidCharacter`, so a program cannot build such
    /// a string today — which is exactly why the check belongs at the boundary and not
    /// at the one place that happens to guard it now. The string is built by hand here,
    /// because nothing in the language can build it.
    #[test]
    fn a_char_that_is_not_a_code_point_is_bad_encoding_on_the_way_out() {
        let _held = ready();
        let object = new("ab");
        assert!(!object.is_null());
        // A high surrogate: a valid `u32`, not a `char`.
        unsafe { object.cast::<u32>().add(1).write(0xD800) };
        assert!(unsafe { read(object) }.is_none());
        assert!(unsafe { text_or_raise(object) }.is_err());
        assert_eq!(
            crate::task().inflight,
            alm_core::Predefined::BadEncoding.index() as i32
        );
        let mut place = object;
        unsafe { crate::alm_release(&mut place, string_type()) };
    }
}
