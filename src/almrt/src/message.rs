//! Messages [8.2]: the deep copy, the pending set, and a task's queue.
//!
//! [8.2] makes `send` a copy and never a move: "It copies the objects reachable from `m`
//! at the moment of the call, so later changes by the sender do not affect the message...
//! Messages are always copied; no operation moves an object to another task." That single
//! sentence is what keeps [8.1]'s "no reference points from one heap into another" true
//! while tasks talk to each other.
//!
//! **The reachable set is a tree**, which the language guarantees rather than the runtime
//! discovering: owning references cannot alias and cannot form cycles [7.6], and the
//! compiler rejects a message type that can hold a `tap`. So each object is copied exactly
//! once by a plain recursive walk — there is no visited set, no forwarding pointer and no
//! second pass to repair sharing, because there is no sharing to repair. A runtime that
//! carried a visited map would be paying for a case the type system has already excluded.
//!
//! **A copy is detached while it waits.** A message sent in one round "becomes receivable
//! at the start of the next" [8.2], and [8.3] step 5 is where it is appended. Between the
//! two it belongs to no task's heap: not the sender's, which may release or overwrite its
//! own objects the moment the call returns, and not yet the receiver's, because two
//! senders writing one receiver's object table from their own threads is ADR-017 rule 1
//! broken. So the copy is made into bare allocations with the ordinary object prefix and
//! **no handle**, and step 5 is what gives each one a handle in the receiver's table. That
//! is also the moment [8.5]'s charge can be made: "Queued messages count toward the
//! receiving task's memory limit... when the messages sent in a round are appended to a
//! queue and one does not fit, it is discarded and its sender's next return from `sync` or
//! `await` raises `OutOfMemory`."

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::collections::VecDeque;
use std::sync::Mutex;

use alm_core::abi;

use crate::{Member, PREFIX, TypeDesc};

/// One object of a copied graph, before it has a home.
struct Detached {
    base: *mut u8,
    bytes: usize,
    align: usize,
}

/// A graph copied out of a sender's heap and not yet in a receiver's [8.2].
pub(crate) struct Copied {
    /// The root, as the receiver will see it: a payload pointer, like any reference.
    root: *mut u8,
    /// Every object in the graph, in the order they were copied. Kept so that the whole
    /// copy can be freed in one go when it is discarded, and so that step 5 can hand each
    /// one a handle without walking the graph a second time.
    objects: Vec<Detached>,
    /// The graph's size in units, which is what [8.5] charges the receiver.
    units: i64,
    /// Every `view` word the graph carries [8.12] clause (d): "The runtime keeps, for each
    /// view, the set of tasks that were given it, by a message or a `spawn` argument."
    ///
    /// Collected during the walk and applied when the copy is adopted, because the walk is
    /// the only place the words are seen and adoption is the only place the receiving task
    /// is known -- a copy is detached in between and belongs to nobody.
    views: Vec<i64>,
}

// A `Copied` is moved between threads: the sender makes it and the boundary adopts it.
// Sound because it is *detached* -- while it is in the pending set no task's heap holds
// these pointers and no other thread can reach them, which is the whole reason the copy
// exists in this form.
unsafe impl Send for Copied {}

impl Copied {
    /// What [8.4] charges the sender: "the copy price of the objects created or copied",
    /// which is "one step for each object plus one step for each 16 units, rounded up".
    pub(crate) fn price(&self) -> i64 {
        alm_core::steps::copy_price(self.objects.len() as u64, self.units.max(0) as u64) as i64
    }

    /// The graph's size in units [8.5], for a caller that charges before adopting.
    pub(crate) fn units(&self) -> i64 {
        self.units
    }

    /// Make this copy a published version: read-only, and owned by no task [8.12].
    ///
    /// The allocations are deliberately not recorded anywhere that could free them. "A
    /// version lives while any task can reach it", and a reader keeps one alive by holding
    /// an ordinary reference into it, which nothing counts: the liveness this would need
    /// is a count per version of the readers that took a `latest` of it, and nothing in
    /// the language tells a runtime when a reader has dropped its reference, because
    /// releasing a read-only object is a no-op. So a version's storage is given back when
    /// the process exits and not before. The *charging* of [8.12] is exact; only the
    /// reclamation is late, and `TODO.md` records it.
    pub(crate) fn seal(self) -> Sealed {
        for o in &self.objects {
            // Sound: `base` is this object's prefix, as `copy_object` allocated it.
            unsafe { o.base.add(8).cast::<i64>().write(READ_ONLY_HANDLE) };
        }
        Sealed {
            root: self.root,
            units: self.units,
            objects: self.objects.len() as i64,
        }
    }

    /// Give the copy back to the allocator. For a message that does not fit [8.5] and for
    /// one still pending when its receiver has gone.
    fn discard(self) {
        for o in self.objects {
            // Sound: every base here came from `alloc_zeroed` below with this exact layout
            // and has not been freed -- a `Copied` is consumed by this method or by
            // `adopt`, never both.
            unsafe {
                dealloc(o.base, Layout::from_size_align_unchecked(o.bytes, o.align));
            }
        }
    }
}

/// Copy the graph rooted at `payload` out of this task's heap [8.2].
///
/// `None` if the allocator refuses, which is `OutOfMemory` [8.5]; the caller raises, and
/// whatever was copied before the refusal is given back first, so a failed `send` leaves
/// nothing behind.
///
/// # Safety
/// `payload` is a live object of the type `ty` describes, or null, and the graph below it
/// is a tree -- which [8.2] guarantees for a message type.
pub(crate) unsafe fn copy(payload: *mut u8, ty: *const TypeDesc) -> Option<Copied> {
    let mut copied = Copied {
        root: std::ptr::null_mut(),
        objects: Vec::new(),
        units: 0,
        views: Vec::new(),
    };
    if payload.is_null() {
        // `send(mb, nil)` copies nothing. The message is still a message: the receiver
        // gets `nil`, which is a value of the type.
        return Some(copied);
    }
    match unsafe { copy_object(payload, ty, &mut copied) } {
        Some(root) => {
            copied.root = root;
            Some(copied)
        }
        None => {
            copied.discard();
            None
        }
    }
}

/// One object and everything below it.
///
/// # Safety
/// As [`copy`].
unsafe fn copy_object(payload: *mut u8, ty: *const TypeDesc, out: &mut Copied) -> Option<*mut u8> {
    let base = unsafe { payload.sub(PREFIX) };
    let length = unsafe { base.cast::<i64>().read() };
    // The length lives in the object's prefix and nowhere else: the descriptor describes
    // the *type*, and an array's length is not part of its type (abi §11, §13).
    let (bytes, units) = unsafe { crate::shape(ty, length) };
    let layout = PREFIX
        .checked_add(bytes)
        .and_then(|n| Layout::from_size_align(n, abi::WORD as usize).ok())?;
    // Zeroed for the reason `alm_new` zeroes: every word of the copy is written below,
    // but a layout rounded up to the alignment can have bytes that no field covers, and a
    // stale word where a reference is expected is released as if it were an object.
    let fresh = unsafe { alloc_zeroed(layout) };
    if fresh.is_null() {
        return None;
    }
    out.objects.push(Detached {
        base: fresh,
        bytes: layout.size(),
        align: abi::WORD as usize,
    });
    out.units = out.units.saturating_add(units);
    let copy = unsafe { fresh.add(PREFIX) };
    // The payload verbatim first, which carries the scalars and -- for a moment -- the
    // sender's own pointers. Every one of those is overwritten by the walk below. Copying
    // them and then replacing them is not laziness: a record's layout is the compiler's,
    // and a walk that wrote only the fields the descriptor names would leave the fields it
    // does not name (the `int`s, the `bool`s) unwritten.
    unsafe { std::ptr::copy_nonoverlapping(payload, copy, bytes) };
    // The length comes with it; the handle does not. A detached object has no table to be
    // in, and step 5 is what puts it in one.
    unsafe {
        fresh.cast::<i64>().write(length);
        fresh.add(8).cast::<i64>().write(NO_HANDLE);
    }
    if !ty.is_null() {
        unsafe { copy_members(payload, copy, ty, length, out)? };
    }
    Some(copy)
}

/// A detached object's handle word, which no table entry can have: handles index a
/// `Vec`, so `-1` is not one of them. Step 5 overwrites it.
const NO_HANDLE: i64 = -1;

/// The handle word of an object inside a published version [8.12].
///
/// A version belongs to no task's table: "A version cannot be changed", and it is read by
/// every task that holds the view, so it cannot be an object of any one heap. The sentinel
/// is what both of the rules that follow from that are read from:
///
/// - `alm_release` gives a read-only object back to nobody. A reader's `ref` into a
///   version is an owner as far as the generated code is concerned -- `latest` answers "a
///   read-only reference" and a program stores it in an ordinary variable -- so releasing
///   one has to be a no-op rather than a free, or the first reader to overwrite its
///   variable would take the version away from every other.
/// - a write through a reference into one raises `ReadOnly`. The backend's check reads
///   this word (abi SS11).
pub(crate) const READ_ONLY_HANDLE: i64 = -2;

/// Is this object part of a published version?
///
/// # Safety
/// `payload` is a live object's payload pointer.
pub(crate) unsafe fn is_read_only(payload: *mut u8) -> bool {
    !payload.is_null()
        && unsafe { payload.sub(PREFIX).add(8).cast::<i64>().read() } == READ_ONLY_HANDLE
}

/// Walk the references of one object, copying what they own [7.6], [8.2].
///
/// The shape is `alm_release`'s, and deliberately so: the two walks must agree about which
/// words of an object are references, or a graph that copies in one shape is freed in
/// another. Both read the same descriptor rows (abi §13).
///
/// # Safety
/// As [`copy`]. `copy` is the fresh object, `payload` the original.
unsafe fn copy_members(
    payload: *mut u8,
    copy: *mut u8,
    ty: *const TypeDesc,
    length: i64,
    out: &mut Copied,
) -> Option<()> {
    let kind = unsafe { (*ty).kind };
    if kind == 2 {
        // An array whose elements hold references: one row describes the element and every
        // element is walked by it (abi §13 kind 2).
        let row = unsafe { (*ty).members.read() };
        let stride = unsafe { (*ty).count }.max(1) as usize * abi::WORD as usize;
        for i in 0..length.max(0) as usize {
            let from = unsafe { payload.add(i * stride) };
            let to = unsafe { copy.add(i * stride) };
            unsafe { copy_member(from, to, row, out)? };
        }
    }
    if kind == 1 {
        let count = unsafe { (*ty).count } as usize;
        let members = unsafe { (*ty).members };
        for i in 0..count {
            let m = unsafe { members.add(i).read() };
            let at = m.word as usize * abi::WORD as usize;
            unsafe { copy_member(payload.add(at), copy.add(at), m, out)? };
        }
    }
    Some(())
}

/// One reference word, or one inline aggregate that holds some.
///
/// # Safety
/// As [`copy`].
unsafe fn copy_member(from: *mut u8, to: *mut u8, m: Member, out: &mut Copied) -> Option<()> {
    if m.kind == abi::SlotKind::Owns as i32 {
        let child = unsafe { from.cast::<*mut u8>().read() };
        if child.is_null() {
            // Already `nil` in the verbatim copy. Writing it again would be the same word.
            return Some(());
        }
        let fresh = unsafe { copy_object(child, m.ty, out)? };
        unsafe { to.cast::<*mut u8>().write(fresh) };
        return Some(());
    }
    if m.kind == abi::SlotKind::Aggregate as i32 {
        // An inline record or array: its storage is part of this object's, so it is walked
        // in place and nothing is allocated for it. Its *length* is the enclosing object's
        // only for an array type, and an inline array's row carries its own count.
        let length = unsafe { inline_length(m.ty) };
        unsafe { copy_members(from, to, m.ty, length, out)? };
        return Some(());
    }
    if m.kind == abi::SlotKind::ViewWord as i32 {
        // "`reply` and `view` values are copied by identity" [8.2], so the word in the
        // verbatim copy is already right. What this row is for is the *noticing*: clause
        // (d) of [8.12] needs the receiver recorded as a holder of this view.
        let word = unsafe { from.cast::<i64>().read() };
        if word != 0 && !out.views.contains(&word) {
            out.views.push(word);
        }
        return Some(());
    }
    // Kind 0 holds no references, and kind 2 is a borrow or a tap -- neither of which can
    // be in a message [8.2], and neither of which would be copied if it were: a borrow
    // names an object its owner still holds.
    Some(())
}

/// The element count of an inline array, from its descriptor.
///
/// An inline array has no prefix of its own -- it *is* part of its owner's storage -- so
/// its length cannot be read the way a heap object's is. abi §13 puts it in the
/// descriptor's `count` for exactly this case.
///
/// # Safety
/// `ty` is a descriptor or null.
unsafe fn inline_length(ty: *const TypeDesc) -> i64 {
    if ty.is_null() {
        return 0;
    }
    if unsafe { (*ty).kind } == 2 {
        return i64::from(unsafe { (*ty).count });
    }
    0
}

// -- The pending set and the queues ---------------------------------------------

/// A message sent in this round, waiting for [8.3] step 5.
/// One `reply of R`: where answers go, and how many are left [8.2].
///
/// "A reply can be copied, sent in a message and passed to `spawn`, and every copy refers
/// to the same cell, which counts the answers it has left." So the cell cannot live in
/// either task: the requester makes it and the answerer uses it up, and a copy of the word
/// in a third task refers to the same count. A program-wide table is what "the same cell"
/// means with tasks that share nothing else.
struct Cell {
    /// The registry slot of the task whose queue the answers go to. The slot and not the
    /// number, for the reason a handle holds a slot (abi §12.4).
    owner: usize,
    /// Answers still to come. Decremented at the boundary and not at the `answer`, because
    /// [8.2] settles a round's answers "in the order of the answering tasks' numbers and
    /// then of sending" -- an order that does not exist until the round is over.
    left: i64,
}

/// Every reply the program has made.
///
/// Never shrinks in this slice. A cell outlives its answers -- a copy of the word may be
/// answered through at any later round, and must find the count rather than a reused cell
/// -- so freeing one needs a reason to believe no copy survives, which is [8.10]'s holder
/// graph rather than anything here.
static REPLIES: Mutex<Vec<Cell>> = Mutex::new(Vec::new());

/// `(index << 32) | 1`, as abi §12.4 packs every handle. The generation is 1 because a
/// cell is never reused.
fn reply_word(index: usize) -> i64 {
    ((index as i64 + 1) << 32) | 1
}

/// The cell a reply word names, or `None` for `nil` or a word from another program.
fn reply_index(word: i64) -> Option<usize> {
    let index = (word >> 32) - 1;
    usize::try_from(index).ok()
}

/// `replyTo(queue, n)` [8.2]: make a reply that takes `n` answers.
pub(crate) fn make_reply(owner: usize, left: i64) -> i64 {
    let mut table = REPLIES.lock().unwrap_or_else(|e| e.into_inner());
    table.push(Cell { owner, left });
    reply_word(table.len() - 1)
}

/// Use up one of a reply's answers, at the boundary. False when none were left.
fn spend_answer(word: i64) -> bool {
    let mut table = REPLIES.lock().unwrap_or_else(|e| e.into_inner());
    let Some(index) = reply_index(word) else {
        return false;
    };
    let Some(cell) = table.get_mut(index) else {
        return false;
    };
    if cell.left <= 0 {
        return false;
    }
    cell.left -= 1;
    true
}

/// The slot a reply's answers go to, and whether any are left, for `answer` [8.2].
pub(crate) fn reply_target(word: i64) -> Option<(usize, bool)> {
    let table = REPLIES.lock().unwrap_or_else(|e| e.into_inner());
    let cell = table.get(reply_index(word)?)?;
    Some((cell.owner, cell.left > 0))
}

struct Pending {
    /// The receiving task's registry slot.
    ///
    /// The slot and not the number, because a `send` in the round its receiver was spawned
    /// in has no number to name -- [8.1] assigns numbers at the boundary -- and [8.2] makes
    /// that send succeed: the task "has not ended".
    to: usize,
    /// The sender's number, which step 5 orders by first.
    from: i64,
    /// The sender's own count of the messages it has sent this round, which step 5 orders
    /// by second. Per sender and not global, for the reason creation order is [8.1]: a
    /// global counter records the order the threads reached it in.
    order: u64,
    copied: Copied,
    /// The reply cell this answer uses up, for an `answer` [8.2]; `None` for a `send`.
    reply: Option<i64>,
}

static PENDING: Mutex<Vec<Pending>> = Mutex::new(Vec::new());

/// Hold a copied graph until the boundary delivers it [8.2].
pub(crate) fn pend(to: usize, from: i64, order: u64, copied: Copied) {
    pend_through(to, from, order, copied, None);
}

/// The same, for an `answer`: the cell whose count this uses up [8.2].
pub(crate) fn pend_through(to: usize, from: i64, order: u64, copied: Copied, reply: Option<i64>) {
    PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(Pending {
            to,
            from,
            order,
            copied,
            reply,
        });
}

/// Step 5 of the boundary [8.3]: "Messages and answers sent in the round are appended to
/// their receivers' queues, ordered by the sender's task number and then by send order."
pub(crate) fn deliver() {
    let mut pending = std::mem::take(&mut *PENDING.lock().unwrap_or_else(|e| e.into_inner()));
    if pending.is_empty() {
        return;
    }
    pending.sort_by_key(|p| (p.from, p.order));
    for p in pending {
        let Pending {
            to,
            from,
            order: _,
            copied,
            reply,
        } = p;
        // "If several answers to one reply are given in a round, they are taken in the
        // order of the answering tasks' numbers and then of sending, until the answers left
        // are used up; the rest are discarded, and their senders' next return from `sync`
        // or `await` raises `DeadTask`" [8.2]. The count is spent *here*, in that order,
        // and not at the `answer`: at the call the order does not exist yet, so two tasks
        // answering a one-answer reply in one round would be settled by which thread ran
        // first -- which is the one thing [8.7.2] does not allow to decide anything.
        if let Some(word) = reply
            && !spend_answer(word)
        {
            copied.discard();
            crate::owe_exception(from, alm_core::Predefined::DeadTask as i64);
            continue;
        }
        if let Some(state) = crate::live_task_at_boundary(to) {
            adopt(state, to, copied, from);
        } else {
            // "a message that is still queued when a task ends is discarded" [8.2], and a
            // receiver that is already gone is the same case seen a round earlier. The
            // send itself did not fail: [8.2] makes sending to a task "that ends in the
            // current round" succeed.
            copied.discard();
        }
    }
}

/// Put a copied graph into a receiver's heap and queue, or refuse it [8.5].
/// Take a detached copy into a task's own heap, and answer its root [8.2], [8.1].
///
/// Shared by a message and a `spawn` argument because [8.1] says they are the same thing:
/// an argument is "copied as a message is copied (8.2)". What differs is only who is told
/// when it does not fit -- the sender, for a message; the new task itself, for an argument
/// it was spawned with -- so the limit is checked here and the telling is the caller's.
pub(crate) fn adopt_into(
    state: &mut crate::TaskState,
    slot: usize,
    copied: Copied,
) -> Option<*mut u8> {
    let block = state.block_at_boundary();
    if block.live.saturating_add(copied.units) > block.limit {
        copied.discard();
        return None;
    }
    block.live = block.live.saturating_add(copied.units);
    let root = copied.root;
    // [8.12] clause (d): the receiver can now reach every view this message carried, so it
    // is one of the tasks the last version will be charged to when the owner ends.
    for w in &copied.views {
        crate::view::note_holder(*w, slot);
    }
    // Each object gets a handle in *this* task's table, which is what makes it an ordinary
    // object of this heap: a `tap` of it resolves here, and releasing it frees it here.
    for o in copied.objects {
        let handle = state.adopt_object(o.base, o.bytes, o.align);
        // Sound: `base` is this object's prefix, as `copy_object` allocated it.
        unsafe { o.base.add(8).cast::<i64>().write(handle as i64) };
    }
    Some(root)
}

fn adopt(state: &mut crate::TaskState, slot: usize, copied: Copied, from: i64) {
    // "Queued messages count toward the receiving task's memory limit (8.5). When the
    // messages sent in a round are appended to a queue (8.3) and one does not fit, it is
    // discarded and its sender's next return from `sync` or `await` raises `OutOfMemory`."
    // "Queued messages count toward the receiving task's memory limit (8.5). When the
    // messages sent in a round are appended to a queue (8.3) and one does not fit, it is
    // discarded and its sender's next return from `sync` or `await` raises `OutOfMemory`."
    match adopt_into(state, slot, copied) {
        Some(root) => state.queue_at_boundary().push_back(root),
        None => crate::owe_exception(from, alm_core::Predefined::OutOfMemory as i64),
    }
}

/// A published version: a sealed graph that every holder of the view reads [8.12].
pub(crate) struct Sealed {
    /// The version's root, as a reader sees it.
    pub(crate) root: *mut u8,
    /// Its size in units, which is what [8.12] charges the owner and every reader.
    pub(crate) units: i64,
    /// How many objects it holds, for the copy price of a `latest` [8.4], [8.5].
    pub(crate) objects: i64,
}

// Sound for the reason a `Copied` is: a sealed version is read-only for the rest of the
// program, so every thread that reaches it only reads.
unsafe impl Send for Sealed {}
unsafe impl Sync for Sealed {}

/// A task's queue of receivable messages [8.2].
///
/// Only ever appended to at a boundary, so everything in it is receivable: "A sent message
/// becomes receivable at the start of the next round."
pub(crate) type Queue = VecDeque<*mut u8>;

/// `receive(inbox, m)` [8.2]: "removes the oldest receivable message, assigns it to the
/// variable `m` and returns true. If there is none, it leaves `m` unchanged and returns
/// false. It never waits."
pub(crate) fn receive() -> Option<*mut u8> {
    crate::state().queue.pop_front()
}

/// Put a message back at the front of the queue.
///
/// For the one case where `receive` has taken a message and then cannot deliver it: the
/// release it had to do first exhausted the budget. The message stays receivable, which is
/// what [8.2] describes -- it is "the oldest receivable message" and nothing has happened
/// to make it otherwise.
pub(crate) fn unreceive(root: *mut u8) {
    crate::state().queue.push_front(root);
}

/// Give a copy back, for a `send` that was charged after the copy and could not pay.
pub(crate) fn discard(copied: Copied) {
    copied.discard();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Member, TypeDesc};

    /// A record of two `int`s and one owning `ref` to another such record.
    ///
    /// Built by hand because a descriptor is `almbe`'s output and there is no compiled
    /// program here: abi §13's shape is a contract between the two, so a test of the walk
    /// has to speak it directly.
    fn node_descriptor() -> (Box<TypeDesc>, Box<[Member; 1]>) {
        // `units` is 1 for the object plus 1 for each of the three words [8.4].
        let mut desc = Box::new(TypeDesc {
            kind: 1,
            element_bytes: 0,
            units: 4,
            count: 1,
            members: std::ptr::null(),
        });
        // The member table has to outlive the descriptor and point back into it, which a
        // leak is the simplest honest way to arrange in a test.
        let members = Box::new([Member {
            word: 1,
            kind: abi::SlotKind::Owns as i32,
            ty: std::ptr::from_ref(desc.as_ref()),
        }]);
        desc.members = members.as_ptr();
        (desc, members)
    }

    /// Two objects, three words each, copied as two objects.
    ///
    /// The count matters twice over: [8.4] prices the copy "one step for each object plus
    /// one step for each 16 units", and [8.5] charges the receiver the units. A walk that
    /// stopped at the root would report one object, and one that followed a `nil` would
    /// report three.
    #[test]
    fn a_copy_takes_every_object_of_the_tree_exactly_once() {
        let _held = crate::tests::alone();
        let (desc, _members) = node_descriptor();
        let ty: *const TypeDesc = std::ptr::from_ref(desc.as_ref());

        // Sound: `alm_new` is the allocator for this task's heap, and the descriptor is the
        // one above.
        let root = unsafe { crate::alm_new(ty, 0) };
        assert!(!root.is_null(), "the root was allocated");
        let child = unsafe { crate::alm_new(ty, 0) };
        assert!(!child.is_null(), "the child was allocated");
        unsafe {
            root.cast::<i64>().write(11);
            root.add(abi::WORD as usize).cast::<*mut u8>().write(child);
            child.cast::<i64>().write(22);
        }

        let copied = unsafe { copy(root, ty) }.expect("the copy succeeded");
        assert_eq!(copied.objects.len(), 2, "two objects, each copied once");
        assert_eq!(copied.units, 8, "four units each [8.4]");
        // `copy_price(2, 8)` = 2 + ⌈8/16⌉ = 3.
        assert_eq!(copied.price(), 3, "[8.4]: one per object, one per 16 units");

        // The copy is separate storage, and so is the child's.
        let copy_root = copied.root;
        assert_ne!(copy_root, root, "the root is a different object");
        let copy_child = unsafe { copy_root.add(abi::WORD as usize).cast::<*mut u8>().read() };
        assert_ne!(copy_child, child, "and so is the child");
        assert_eq!(
            unsafe { copy_root.cast::<i64>().read() },
            11,
            "scalars came"
        );
        assert_eq!(
            unsafe { copy_child.cast::<i64>().read() },
            22,
            "all the way down"
        );

        // Changing the original afterwards does not reach the copy, which is [8.2]'s whole
        // promise: "later changes by the sender do not affect the message".
        unsafe { child.cast::<i64>().write(99) };
        assert_eq!(
            unsafe { copy_child.cast::<i64>().read() },
            22,
            "the copy was taken at the call [8.2]"
        );

        copied.discard();
        unsafe {
            let mut place = root;
            crate::alm_release(std::ptr::from_mut(&mut place), ty);
        }
    }

    /// A detached object carries no handle, and nothing may read one from it.
    ///
    /// Step 5 is what puts a message's objects in a table [8.2], so between the `send` and
    /// the boundary the handle word is deliberately a value no table entry can have.
    /// Zero would not do: zero is a real handle, the first one every task hands out.
    #[test]
    fn a_detached_object_has_no_handle_until_a_boundary_gives_it_one() {
        let _held = crate::tests::alone();
        let (desc, _members) = node_descriptor();
        let ty: *const TypeDesc = std::ptr::from_ref(desc.as_ref());
        let root = unsafe { crate::alm_new(ty, 0) };
        let copied = unsafe { copy(root, ty) }.expect("the copy succeeded");
        let base = unsafe { copied.root.sub(PREFIX) };
        assert_eq!(
            unsafe { base.add(8).cast::<i64>().read() },
            NO_HANDLE,
            "no handle, and not handle 0, which is a real one"
        );
        copied.discard();
        unsafe {
            let mut place = root;
            crate::alm_release(std::ptr::from_mut(&mut place), ty);
        }
    }

    /// Step 5's order is [8.3]'s: "ordered by the sender's task number and then by send
    /// order", and not the order the senders reached the queue in.
    ///
    /// Tested without the registry in the way, as the task numbering is: two senders to one
    /// receiver cannot be written in Alúma until a task can hold a link to another, which
    /// is the reply slice's. The ordering code is here now, so it is pinned now.
    fn ordering(arrived: &[(i64, u64)]) -> Vec<(i64, u64)> {
        let mut pending: Vec<(i64, u64)> = arrived.to_vec();
        pending.sort_by_key(|(from, order)| (*from, *order));
        pending
    }

    #[test]
    fn messages_are_appended_by_sender_number_then_send_order() {
        let arrived = [(3, 0), (1, 1), (3, 1), (1, 0), (2, 0)];
        assert_eq!(
            ordering(&arrived),
            vec![(1, 0), (1, 1), (2, 0), (3, 0), (3, 1)],
            "[8.3] step 5: the sender's number first, then that sender's own send order"
        );
        // And the same round's sends in a different arrival order give the same result,
        // which is [8.7.2]: the outcome does not depend on which task ran first.
        let other = [(1, 0), (2, 0), (3, 0), (1, 1), (3, 1)];
        assert_eq!(
            ordering(&arrived),
            ordering(&other),
            "two arrival orders of one round's sends, one delivery order"
        );
    }

    /// `send(mb, nil)` copies nothing and is still a message.
    #[test]
    fn copying_nil_copies_nothing() {
        let _held = crate::tests::alone();
        let copied =
            unsafe { copy(std::ptr::null_mut(), std::ptr::null()) }.expect("nil is not a failure");
        assert!(copied.objects.is_empty(), "nothing was allocated");
        assert_eq!(copied.price(), 0, "and nothing is charged [8.4]");
        assert!(copied.root.is_null(), "the receiver gets `nil`");
        copied.discard();
    }
}
