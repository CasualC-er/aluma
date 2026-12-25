//! Shared values [4.2]: read-only data every task reads without copying it.
//!
//! "Each initializer runs in a pseudo-task of its own, numbered 0, with a private heap.
//! Its result is then copied into the shared region the way a message is copied (8.2):
//! substructure that is reachable by several paths is copied once and cycles are
//! preserved. The copy is marked read-only."
//!
//! **The copy is not the message copy**, and that sentence is why. A message's reachable
//! set is a tree -- owning references cannot alias or cycle [7.6] and the compiler keeps a
//! `tap` out of a message type -- so `message::copy` needs no visited set and deliberately
//! has none. A shared value is built by an initializer that may have made any graph at all,
//! and [4.2] requires the sharing and the cycles to *survive*: the same object reached twice
//! must be one object on the other side. So this walk carries a map from the original
//! payload to its copy, and a second arrival at an object stores the pointer the first one
//! made.
//!
//! Where a shared object and a version object are the same thing, they share the
//! machinery: both carry `message::READ_ONLY_HANDLE` in the prefix (abi §11), which is what
//! makes `alm_release` a no-op on one and a write through a reference into one raise
//! `ReadOnly` -- [4.2]'s "every object in the shared region is read-only" and [8.12]'s "a
//! version cannot be changed" are one rule in the implementation because they are one rule
//! in the machine.
//!
//! **The region is never collected.** "The shared region lives as long as the program, is
//! never collected, and is not counted in any task's live size." That is the spec's own
//! requirement here, not the concession it is for a version.

use std::alloc::{Layout, alloc_zeroed};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

use alm_core::abi;

use crate::{Member, PREFIX, TypeDesc, message};

/// Set while an initializer runs [4.2].
///
/// A plain static and not a thread-local: the initializers run one at a time on the
/// process's own thread, before round 1 and before any task thread exists, so there is
/// never a second thread to disagree with. "Before round 1, the shared values are built one
/// at a time" is what makes that true, and it is checked rather than assumed -- `enter`
/// refuses to nest.
static IN_INITIALIZER: AtomicBool = AtomicBool::new(false);

/// Units of the shared region, against `--shared-memory` [8.9].
static REGION_UNITS: AtomicI64 = AtomicI64::new(0);

/// Is this task running a `share` initializer? [4.2]'s `BadContext` set asks this.
pub(crate) fn in_initializer() -> bool {
    IN_INITIALIZER.load(Ordering::Relaxed)
}

/// Mark the start of one initializer.
fn enter() {
    let was = IN_INITIALIZER.swap(true, Ordering::Relaxed);
    assert!(!was, "a `share` initializer inside another [4.2]");
}

fn leave() {
    IN_INITIALIZER.store(false, Ordering::Relaxed);
}

/// "Writes ... and the task, handle and view operations ... raise `BadContext`" [4.2].
///
/// One helper rather than the same three lines at thirty call sites, and it answers
/// *whether it raised* so that each caller's next line is its own status return.
pub(crate) fn refused() -> bool {
    if !in_initializer() {
        return false;
    }
    crate::raise(alm_core::Predefined::BadContext);
    true
}

/// Copy a graph into the shared region and mark it read-only [4.2].
///
/// Returns the root the program will see, or null having raised. Null is also the answer
/// for a null root, which is a shared value of `nil` and not a failure -- the caller tells
/// them apart by asking whether an exception is in flight, as every allocation point does.
///
/// # Safety
/// `payload` is a live object of the initializer's heap, or null, and `ty` describes it.
unsafe fn seal(payload: *mut u8, ty: *const TypeDesc) -> *mut u8 {
    if payload.is_null() {
        return std::ptr::null_mut();
    }
    let mut seen: HashMap<*mut u8, *mut u8> = HashMap::new();
    let mut units = 0i64;
    let copied = unsafe { copy_object(payload, ty, &mut seen, &mut units) };
    if copied.is_null() {
        return std::ptr::null_mut();
    }
    // "`--shared-memory`: size limit of the shared region, in size units" [8.9]. Checked
    // after the walk for the reason every copy price is: the graph's shape is the run's.
    // Nothing is given back on a refusal -- the region is never collected [4.2], and an
    // initializer that passed the limit ends the program before round 1 anyway.
    let total = REGION_UNITS.fetch_add(units, Ordering::Relaxed) + units;
    if total > crate::shared_memory_limit() {
        crate::raise(alm_core::Predefined::OutOfMemory);
        return std::ptr::null_mut();
    }
    copied
}

/// One object, and everything below it, with sharing and cycles preserved.
///
/// The map is consulted *before* the children are walked and written *before* them too:
/// an object that reaches itself must find its own copy already recorded, or the walk
/// would not terminate. That ordering is the whole of cycle preservation.
///
/// # Safety
/// As [`seal`].
unsafe fn copy_object(
    payload: *mut u8,
    ty: *const TypeDesc,
    seen: &mut HashMap<*mut u8, *mut u8>,
    units: &mut i64,
) -> *mut u8 {
    if let Some(already) = seen.get(&payload) {
        // "substructure that is reachable by several paths is copied once and cycles are
        // preserved" [4.2].
        return *already;
    }
    let base = unsafe { payload.sub(PREFIX) };
    let length = unsafe { base.cast::<i64>().read() };
    let (bytes, size) = unsafe { crate::shape(ty, length) };
    let Ok(layout) = PREFIX
        .checked_add(bytes)
        .ok_or(())
        .and_then(|n| Layout::from_size_align(n, abi::WORD as usize).map_err(|_| ()))
    else {
        crate::raise(alm_core::Predefined::OutOfMemory);
        return std::ptr::null_mut();
    };
    let fresh = unsafe { alloc_zeroed(layout) };
    if fresh.is_null() {
        crate::raise(alm_core::Predefined::OutOfMemory);
        return std::ptr::null_mut();
    }
    *units = units.saturating_add(size);
    let copy = unsafe { fresh.add(PREFIX) };
    // The payload verbatim first, which carries the scalars, then the references are
    // overwritten -- the same order and the same reason as a message copy: a record's
    // layout is the compiler's, and a walk that wrote only the fields the descriptor names
    // would leave the `int`s unwritten.
    unsafe { std::ptr::copy_nonoverlapping(payload, copy, bytes) };
    unsafe {
        fresh.cast::<i64>().write(length);
        fresh.add(8).cast::<i64>().write(message::READ_ONLY_HANDLE);
    }
    seen.insert(payload, copy);
    if !ty.is_null() {
        unsafe { copy_members(payload, copy, ty, length, seen, units) };
    }
    copy
}

/// The references of one object. The shape is `message::copy_members`' and
/// `alm_release`'s: all three read the same descriptor rows (abi §13).
///
/// # Safety
/// As [`seal`].
unsafe fn copy_members(
    payload: *mut u8,
    copy: *mut u8,
    ty: *const TypeDesc,
    length: i64,
    seen: &mut HashMap<*mut u8, *mut u8>,
    units: &mut i64,
) {
    let kind = unsafe { (*ty).kind };
    if kind == 2 {
        let row = unsafe { (*ty).members.read() };
        let stride = unsafe { (*ty).count }.max(1) as usize * abi::WORD as usize;
        for i in 0..length.max(0) as usize {
            let from = unsafe { payload.add(i * stride) };
            let to = unsafe { copy.add(i * stride) };
            unsafe { copy_member(from, to, row, seen, units) };
        }
    }
    if kind == 1 {
        let count = unsafe { (*ty).count } as usize;
        let members = unsafe { (*ty).members };
        for i in 0..count {
            let m = unsafe { members.add(i).read() };
            let at = m.word as usize * abi::WORD as usize;
            unsafe { copy_member(payload.add(at), copy.add(at), m, seen, units) };
        }
    }
}

/// One reference word, or one inline aggregate holding some.
///
/// # Safety
/// As [`seal`].
unsafe fn copy_member(
    from: *mut u8,
    to: *mut u8,
    m: Member,
    seen: &mut HashMap<*mut u8, *mut u8>,
    units: &mut i64,
) {
    if m.kind == abi::SlotKind::Owns as i32 {
        let child = unsafe { from.cast::<*mut u8>().read() };
        if child.is_null() {
            return;
        }
        let fresh = unsafe { copy_object(child, m.ty, seen, units) };
        unsafe { to.cast::<*mut u8>().write(fresh) };
        return;
    }
    if m.kind == abi::SlotKind::Aggregate as i32 {
        let length = if unsafe { (*m.ty).kind } == 2 {
            i64::from(unsafe { (*m.ty).count })
        } else {
            0
        };
        unsafe { copy_members(from, to, m.ty, length, seen, units) };
    }
    // Kind 0 holds no references. Kind 2 is a borrow or a tap, and a `tap` cannot be in a
    // shared value at all [4.2]; kind 4 is a `view`, which cannot either.
}

/// Run one initializer and seal its result [4.2].
///
/// `init` is the lowered initializer, which takes nothing and answers the share's value;
/// `global` is where the sealed word goes, and `ty` describes the value. Answers the
/// initializer's status, so that `alm_shares` can stop at the first failure: "If an
/// exception leaves an initializer, or a limit is exceeded, the program ends with status 1
/// before round 1."
///
/// # Safety
/// `init` is an initializer the artifact defines, `global` a one-word global of the same
/// program, and `ty` the descriptor of the share's type (abi §13).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alm_share_init(
    init: unsafe extern "C" fn(*mut i64) -> i32,
    global: *mut i64,
    ty: *const TypeDesc,
) -> i32 {
    enter();
    let mut value: i64 = 0;
    // The initializer's own limits: "An initializer is limited by the step budget, the
    // memory limit and the shared-region limit, all of them compiler options" -- and
    // `--init-steps` and `--init-memory` are initializer-specific, so the pseudo-task gets
    // them rather than `--steps` and `--memory`.
    crate::begin_initializer();
    let status = unsafe { init(&raw mut value) };
    if status != abi::status::OK {
        leave();
        return status;
    }
    // A value type -- an `int`, a record, a fixed-length array [4.2] -- is its own word and
    // has nothing to seal. Only a reference names a graph, and `ty` is null for the rest.
    let sealed = if ty.is_null() {
        value
    } else {
        // Sound: the initializer's result is a live object of its heap, or null.
        let root = unsafe { seal(value as *mut u8, ty) };
        if root.is_null() && value != 0 {
            leave();
            return abi::status::RAISED;
        }
        root as i64
    };
    // Sound: a one-word global of the same program.
    unsafe { global.write(sealed) };
    leave();
    abi::status::OK
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [4.2]: "substructure that is reachable by several paths is copied once and cycles
    /// are preserved."
    ///
    /// The one thing this walk does that the message walk must not: a visited map. A copy
    /// without one would not terminate on the cycle, and would duplicate the shared child
    /// -- which `~` can tell apart, since [4.2] lets a shared reference be "compared with
    /// `~`".
    #[test]
    fn the_same_object_reached_twice_is_copied_once() {
        // A wrapper so a descriptor can be a `static`: a raw pointer is not `Sync`, and
        // the descriptors are read and never written. The same wrapper `dec.rs` uses.
        struct Fixed<T>(T);
        unsafe impl<T> Sync for Fixed<T> {}

        // Two fields, both owning, pointing at one child.
        static CHILD: Fixed<TypeDesc> = Fixed(TypeDesc {
            kind: 1,
            element_bytes: 0,
            units: 2,
            count: 0,
            members: std::ptr::null(),
        });
        static MEMBERS: Fixed<[Member; 2]> = Fixed([
            Member {
                word: 0,
                kind: abi::SlotKind::Owns as i32,
                ty: &raw const CHILD.0,
            },
            Member {
                word: 1,
                kind: abi::SlotKind::Owns as i32,
                ty: &raw const CHILD.0,
            },
        ]);
        static PARENT: Fixed<TypeDesc> = Fixed(TypeDesc {
            kind: 1,
            element_bytes: 0,
            units: 3,
            count: 2,
            members: MEMBERS.0.as_ptr(),
        });
        // Built by hand rather than with `alm_new`: an allocation claims this task's
        // registry entry, and the runtime's tests run on threads of their own, so a second
        // test that allocates would be ADR-017 rule 1 broken. This walk reads prefixes and
        // payloads and asks the registry nothing, so a bare allocation is all it needs.
        fn object(words: usize) -> *mut u8 {
            let layout =
                Layout::from_size_align(PREFIX + words * 8, abi::WORD as usize).expect("a layout");
            // Sound: a fresh allocation of this layout, freed by nothing in this test --
            // the region is never collected [4.2], and neither is the fixture.
            let base = unsafe { alloc_zeroed(layout) };
            assert!(!base.is_null());
            unsafe { base.add(PREFIX) }
        }
        let child = object(1);
        let parent = object(2);
        unsafe {
            parent.cast::<*mut u8>().write(child);
            parent.add(8).cast::<*mut u8>().write(child);
        }
        let mut seen = HashMap::new();
        let mut units = 0;
        let copy = unsafe { copy_object(parent, &raw const PARENT.0, &mut seen, &mut units) };
        assert!(!copy.is_null());
        let a = unsafe { copy.cast::<*mut u8>().read() };
        let b = unsafe { copy.add(8).cast::<*mut u8>().read() };
        assert_eq!(a, b, "one child, reached twice, must be one object [4.2]");
        assert_ne!(a, child, "and it must be the copy, not the original");
        // The parent and one child, not the parent and two: 3 + 2.
        assert_eq!(units, 5);
        // "The copy is marked read-only" [4.2].
        assert!(unsafe { message::is_read_only(copy) });
        assert!(unsafe { message::is_read_only(a) });
    }
}
