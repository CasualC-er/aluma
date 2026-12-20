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

/// The code points of a string object, as a Rust `String`.
///
/// `nil` reads as empty rather than raising: a `String` parameter that is `nil` is a
/// reference that names nothing, and [9.2]'s `write` has nothing to write. (`NilReference`
/// is for reaching *through* a reference [7.5], which this is not.)
///
/// # Safety
/// `s` is a `ref array of char` as `abi.md` §11 lays one out, or null.
pub(crate) unsafe fn read(s: *const u8) -> String {
    if s.is_null() {
        return String::new();
    }
    let length = unsafe { s.sub(16).cast::<i64>().read() };
    let mut text = String::with_capacity(length as usize);
    for i in 0..length {
        let point = unsafe { s.cast::<u32>().add(i as usize).read() };
        // A `char` is a code point [7.3] and `chr` already refused anything else with
        // `InvalidCharacter`, so a value that is not one cannot have got in here. The
        // replacement is for a corrupted heap, where panicking would be worse.
        text.push(char::from_u32(point).unwrap_or('\u{FFFD}'));
    }
    text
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
            let s = unsafe { read(text.read()) };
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
