//! `almrt`: the runtime compiled programs link against.
//!
//! `documentation/abi.md` is normative for every layout and every symbol here, and
//! `alm_core::abi` is its machine-readable half — this crate reads the offsets from
//! there rather than restating them, so a change to the ABI cannot be half-applied.
//!
//! Phase 4 is the **sequential** runtime: one task, one round, no scheduler. The task
//! block, the frame list, the step balance and the object table are all shaped for what
//! comes later, but nothing here parks for anyone else's sake.
//!
//! Unsafe is unavoidable: this is the code that owns the representation compiled code
//! addresses by offset. Each block says which part of `abi.md` makes it sound.

use std::alloc::{Layout, alloc, dealloc};
use std::cell::UnsafeCell;
use std::io::Write;

use alm_core::abi;

mod report;
mod text;

/// The task block of `abi.md` §2.
#[repr(C)]
pub struct Task {
    pub steps: i64,
    pub frames: *mut u8,
    pub live: i64,
    pub limit: i64,
    pub depth: i64,
    pub number: i64,
    pub flags: i64,
    pub inflight: i32,
    pad: i32,
}

// The offsets compiled code uses are `abi::task`'s. If these disagree, every load in
// every generated program reads the wrong field, so they are checked at compile time
// rather than tested.
const _: () = {
    assert!(size_of::<Task>() as u64 == abi::task::SIZE);
    assert!(std::mem::offset_of!(Task, steps) as u64 == abi::task::STEPS);
    assert!(std::mem::offset_of!(Task, frames) as u64 == abi::task::FRAMES);
    assert!(std::mem::offset_of!(Task, live) as u64 == abi::task::LIVE);
    assert!(std::mem::offset_of!(Task, limit) as u64 == abi::task::LIMIT);
    assert!(std::mem::offset_of!(Task, depth) as u64 == abi::task::DEPTH);
    assert!(std::mem::offset_of!(Task, number) as u64 == abi::task::NUMBER);
    assert!(std::mem::offset_of!(Task, flags) as u64 == abi::task::FLAGS);
    assert!(std::mem::offset_of!(Task, inflight) as u64 == abi::task::INFLIGHT);
};

/// A procedure descriptor, `abi.md` §4. Read, never written.
#[repr(C)]
pub struct Desc {
    pub module: *const u8,
    pub name: *const u8,
    pub words: i32,
    pub slots: i32,
    pub slot_map: *const SlotEntry,
    pub sites: *const *const u8,
}

/// One row of a slot map, `abi.md` §4.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SlotEntry {
    pub word: i32,
    pub kind: i32,
}

/// A frame header, `abi.md` §3. The slot words follow it.
#[repr(C)]
pub struct Frame {
    pub prev: *mut Frame,
    pub desc: *const Desc,
    pub site: i32,
    pad: i32,
}

const _: () = {
    assert!(std::mem::offset_of!(Frame, prev) as u64 == abi::frame::PREV);
    assert!(std::mem::offset_of!(Frame, desc) as u64 == abi::frame::DESC);
    assert!(std::mem::offset_of!(Frame, site) as u64 == abi::frame::SITE);
    assert!(size_of::<Frame>() as u64 == abi::frame::WORDS);
};

/// A type descriptor, `abi.md` §13.
#[repr(C)]
pub struct TypeDesc {
    pub kind: i32,
    pub count: i32,
    pub members: *const u8,
}

// The options section and the entry wrapper, which `almbe` emits into every program
// (`abi.md` §9, §10).
unsafe extern "C" {
    #[link_name = "alm_options"]
    static ALM_OPTIONS: [i64; abi::options::FIELDS.len()];
    /// The program's `start`, in one signature whatever form [9.1] gave it (§10).
    #[link_name = "alm_start"]
    safe fn alm_start(code: *mut i64) -> i32;
}

/// Read one option by its index in `abi::options::FIELDS`.
fn option(field: &str) -> i64 {
    let index = abi::options::FIELDS
        .iter()
        .position(|f| *f == field)
        .expect("a field of the options section");
    // Sound: the section is a constant of exactly this shape, emitted by `almbe` into
    // the same program, and `index` is in range by construction.
    unsafe { ALM_OPTIONS[index] }
}

// -- The task ------------------------------------------------------------------

/// One task, which is all of Phase 4: the scheduler is Phase 6.
struct Cell(UnsafeCell<Task>);
// Sound for as long as there is one thread, which the sequential runtime guarantees.
// Phase 6 replaces this with a per-thread task and the guarantee becomes the scheduler's.
unsafe impl Sync for Cell {}

static TASK: Cell = Cell(UnsafeCell::new(Task {
    steps: 0,
    frames: std::ptr::null_mut(),
    live: 0,
    limit: 0,
    depth: 0,
    number: 1,
    flags: 0,
    inflight: -1,
    pad: 0,
}));

/// The task block. Sound by the single-thread invariant above.
#[allow(clippy::mut_from_ref)]
fn task() -> &'static mut Task {
    unsafe { &mut *TASK.0.get() }
}

// -- The heap ------------------------------------------------------------------

/// One entry of the object table, `abi.md` §11.
///
/// It outlives every object that occupies its handle, which is the whole point: a
/// `StaleTap` has to be answerable *after* the object is gone, and the object's own
/// storage is exactly what the next allocation reuses.
#[derive(Clone, Copy)]
struct Entry {
    payload: *mut u8,
    generation: u32,
    /// Payload bytes, needed to free it again.
    bytes: usize,
    align: usize,
}

struct Objects(UnsafeCell<Vec<Entry>>);
unsafe impl Sync for Objects {}
static OBJECTS: Objects = Objects(UnsafeCell::new(Vec::new()));

#[allow(clippy::mut_from_ref)]
fn objects() -> &'static mut Vec<Entry> {
    unsafe { &mut *OBJECTS.0.get() }
}

/// The prefix every heap object carries: `{ i64 length, i64 handle }` (`abi.md` §11).
const PREFIX: usize = 16;

/// The units [8.4] prices an object at: one for the header, plus its elements.
///
/// Not its byte size. The unit table prices the program and is normative for
/// `OutOfMemory`; bytes describe the machine (`abi.md` §3.1, §11).
fn units(elements: u64) -> i64 {
    1 + elements as i64
}

// -- Entry points (abi §7) -------------------------------------------------------

/// `() -> ptr` — the current task block.
#[unsafe(no_mangle)]
pub extern "C" fn alm_task() -> *mut Task {
    task()
}

/// `(ptr frame) -> i32` — push a frame, and enforce `--depth` [8.9].
///
/// The frame's storage joins the live size here and leaves it in `alm_leave`: [8.5.1]
/// counts frames, which is why the descriptor carries a word count at all.
/// # Safety
/// `frame` is the caller's own zeroed frame with its descriptor stored (abi §3).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alm_enter(frame: *mut Frame) -> i32 {
    let t = task();
    if t.depth >= option("depth") {
        raise(alm_core::Predefined::StackOverflow);
        return abi::status::RAISED;
    }
    // Sound: `frame` is the caller's own `alloca`, already zeroed, with its descriptor
    // stored (abi §3).
    let words = unsafe { (*(*frame).desc).words } as i64;
    if t.live + words > t.limit {
        raise(alm_core::Predefined::OutOfMemory);
        return abi::status::RAISED;
    }
    unsafe {
        (*frame).prev = t.frames.cast();
    }
    t.frames = frame.cast();
    t.depth += 1;
    t.live += words;
    abi::status::OK
}

/// `(ptr frame) -> void` — pop a frame and uncount its storage.
///
/// It does **not** release what the frame owns: generated code does that, on every exit
/// path, because [5.1] runs the deferred calls first and this entry point has no way to.
/// # Safety
/// `frame` is the frame this task most recently entered (abi §3).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alm_leave(frame: *mut Frame) {
    let t = task();
    let words = unsafe { (*(*frame).desc).words } as i64;
    t.frames = unsafe { (*frame).prev }.cast();
    t.depth -= 1;
    t.live -= words;
}

/// `(i64 steps) -> i32` — subtract, then test [8.4].
///
/// Subtract *unconditionally* and test afterwards: "an operation cannot be interrupted:
/// if it costs more than the budget left, it completes and the balance goes negative".
/// The balance is signed for the same reason — an unsigned one would wrap into an
/// enormous positive budget at exactly the moment the task should stop.
#[unsafe(no_mangle)]
pub extern "C" fn alm_charge(steps: i64) -> i32 {
    let t = task();
    t.steps -= steps;
    i32::from(t.steps <= 0)
}

/// `() -> void` — park until a round refreshes the budget [8.4].
///
/// With one task and no scheduler there is nobody to park for, so the round simply
/// advances. `--strict-steps` is the case that is *not* a yield: [8.4] makes a spent
/// budget raise `OutOfSteps` instead, and the task does not continue.
#[unsafe(no_mangle)]
pub extern "C" fn alm_yield() {
    let t = task();
    if t.flags & abi::task::FLAG_STRICT_STEPS as i64 != 0 {
        raise(alm_core::Predefined::OutOfSteps);
        return;
    }
    // A round boundary is where buffered output reaches the file [8.3].
    text::flush();
    t.steps = option("steps");
}

/// `(ptr type, i64 n) -> ptr` — allocate, counting it into the live size [8.5.1].
///
/// Answers null when the allocation would pass the limit, having raised `OutOfMemory`:
/// its result is the object, so it has no status to return, and the caller branches on
/// the null (abi §11).
#[unsafe(no_mangle)]
pub extern "C" fn alm_new(_ty: *const TypeDesc, n: i64) -> *mut u8 {
    if n < 0 {
        raise(alm_core::Predefined::NegativeSize);
        return std::ptr::null_mut();
    }
    let t = task();
    let cost = units(n as u64);
    if t.live + cost > t.limit {
        raise(alm_core::Predefined::OutOfMemory);
        return std::ptr::null_mut();
    }
    // Four bytes an element: `char` is a 32-bit code point and every other element type
    // is a word. The element size belongs in the type descriptor and arrives with the
    // record and array slices; until then this is the one shape allocated.
    let bytes = PREFIX + (n as usize) * 4;
    let align = 8;
    let layout = Layout::from_size_align(bytes, align).expect("a valid layout");
    // Sound: a non-zero size, a power-of-two alignment, and the result is checked.
    let base = unsafe { alloc(layout) };
    if base.is_null() {
        raise(alm_core::Predefined::OutOfMemory);
        return std::ptr::null_mut();
    }
    let table = objects();
    let handle = table.len();
    table.push(Entry {
        payload: unsafe { base.add(PREFIX) },
        generation: 1,
        bytes,
        align,
    });
    // The prefix: length first, because the bounds check of [7.3] reads it on every
    // index, then the handle, so that taking a tap from a `ref` is one load (abi §11).
    unsafe {
        base.cast::<i64>().write(n);
        base.add(8).cast::<i64>().write(handle as i64);
    }
    t.live += cost;
    unsafe { base.add(PREFIX) }
}

/// `(ptr place, ptr type) -> i64` — release a graph, returning the objects freed [8.4].
///
/// The count is the return value because [8.4] prices a release per object and that
/// number does not exist until the walk is done (abi §13). Releasing `nil` frees nothing
/// and costs nothing, which is what makes release idempotent (ir §3.4).
/// # Safety
/// `place` is a place holding a reference of the type `ty` describes, or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alm_release(place: *mut *mut u8, ty: *const TypeDesc) -> i64 {
    if place.is_null() {
        return 0;
    }
    let payload = unsafe { *place };
    if payload.is_null() {
        return 0;
    }
    // Kind 0 is the only descriptor `almbe` emits so far: an object that owns no
    // references, where releasing is freeing it and nothing else (abi §13).
    let kind = if ty.is_null() {
        0
    } else {
        unsafe { (*ty).kind }
    };
    debug_assert_eq!(kind, 0, "only kind 0 descriptors exist yet");
    let base = unsafe { payload.sub(PREFIX) };
    let length = unsafe { base.cast::<i64>().read() };
    let handle = unsafe { base.add(8).cast::<i64>().read() } as usize;

    let table = objects();
    if let Some(entry) = table.get_mut(handle) {
        // The generation moves on before the storage is reused, which is what makes a
        // later tap dereference answer `StaleTap` instead of reading a new object.
        entry.generation = entry.generation.wrapping_add(1);
        entry.payload = std::ptr::null_mut();
        let layout = Layout::from_size_align(entry.bytes, entry.align).expect("the layout it had");
        unsafe { dealloc(base, layout) };
    }
    task().live -= units(length as u64);
    unsafe { *place = std::ptr::null_mut() };
    1
}

/// `(i32 exception, ptr module, ptr name) -> void` (abi §7).
/// # Safety
/// `module` and `name` are NUL-terminated program data, or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alm_raise(exception: i32, _module: *const u8, _name: *const u8) {
    report::capture(exception);
    task().inflight = exception;
}

/// `() -> void` — write the [7.5] report for the in-flight exception.
#[unsafe(no_mangle)]
pub extern "C" fn alm_report() {
    report::write();
}

/// Raise a predefined exception from inside the runtime.
fn raise(which: alm_core::Predefined) {
    // Sound: two nulls, which `alm_raise` documents as allowed.
    unsafe { alm_raise(which.index() as i32, std::ptr::null(), std::ptr::null()) };
}

// -- main ----------------------------------------------------------------------

/// The program's entry point. `almrt` owns it (abi §10).
///
/// Not compiled under `cfg(test)`: this crate's own test binary needs Rust's `main`,
/// and two entry symbols is a link error. The staticlib the programs link against is
/// built without `cfg(test)`, so it always has this one.
///
/// # Safety
/// Called by the C runtime with the usual `argc`/`argv`.
#[cfg(not(test))]
#[unsafe(no_mangle)]
pub extern "C" fn main(_argc: i32, _argv: *const *const u8) -> i32 {
    let t = task();
    t.steps = option("steps");
    t.limit = option("memory");
    if option("strict_steps") != 0 {
        t.flags |= abi::task::FLAG_STRICT_STEPS as i64;
    }

    let mut code: i64 = 0;
    let status = alm_start(&mut code);
    text::flush();
    if status != abi::status::OK {
        report::write();
        let _ = std::io::stderr().flush();
        return 1;
    }
    // [9.1]: "A `proc` form exits with status 0, and an `int` form exits with the value
    // it returns, which must be in 0 to 255". The range is checked at the `return`, so
    // by here it holds.
    code as i32
}
