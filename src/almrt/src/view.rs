//! Views [8.12]: published state that one task writes and any number of tasks read.
//!
//! "`publisher of R` is the owner's unique end, and `view of R` is the end that is shared.
//! They stand to each other as `inbox` and `mailbox` do." So both ends are one word, as a
//! handle is (abi §12.6), and what differs is what a program may do with each: the checker
//! lets only a `publisher` be published through and only a `view` be read, and the runtime
//! checks that the task publishing really is the owner.
//!
//! **A version belongs to no task's heap.** It is read by every holder of the view, and no
//! heap is shared, so a version cannot be an object of one: it is a sealed copy, made by
//! the same walk a message is made by, with every object marked read-only
//! (`message::READ_ONLY_HANDLE`). That one mark carries both of the rules that follow:
//! releasing an object of a version is a no-op, and a write through a reference into one
//! raises `ReadOnly`.
//!
//! **A publish becomes visible at a boundary**, not at the call: "The version becomes
//! visible at the next boundary (8.3, step 6). If a task publishes several times in a
//! round, the last one wins." So a cell holds a *pending* snapshot as well as the current
//! one, and step 6 is the only place the current one changes -- which is what makes
//! "version numbers count visible versions" true however many times the owner published.

use std::sync::Mutex;

use alm_core::abi;

use crate::message::{self, Sealed};

/// One view: the pair that `newView` makes, named by one word from both ends [8.12].
struct Cell {
    /// The registry slot of the owner -- the task that holds the `publisher`. The slot and
    /// not the number, for the reason every handle holds a slot (abi §12.4): a view made
    /// in the round its owner was spawned in has no number to name yet.
    owner: usize,
    /// The snapshot `publish` took in this round, waiting for step 6. At most one, because
    /// "if a task publishes several times in a round, the last one wins" -- a second
    /// publish replaces this and is charged on its own, since "two publishes in one round
    /// are both charged until the boundary".
    pending: Option<Sealed>,
    /// The version readers see now, and the units the owner is charged for it.
    current: Option<Sealed>,
    /// "Version numbers count visible versions, starting at 1." Incremented at step 6 and
    /// nowhere else.
    number: i64,
    /// Set at step 3, when the owner is recorded as ended. "If the owner ends, the last
    /// version stays readable and `ended` is true."
    owner_ended: bool,
    /// Every task that was given this view, and the owner: "The runtime keeps, for each
    /// view, the set of tasks that were given it, by a message or a `spawn` argument, and
    /// the owner." What clause (d) charges when the owner ends.
    holders: Vec<usize>,
}

/// Every view the program has made.
///
/// Never shrinks, for the reason the reply table does not: a copy of the word may be read
/// through at any later round and must find the cell rather than a reused one.
static VIEWS: Mutex<Vec<Cell>> = Mutex::new(Vec::new());

fn views() -> std::sync::MutexGuard<'static, Vec<Cell>> {
    VIEWS.lock().unwrap_or_else(|e| e.into_inner())
}

/// `(index << 32) | 1`, as abi §12.4 packs every handle. The generation is 1 because a
/// cell is never reused.
fn word(index: usize) -> i64 {
    ((index as i64 + 1) << 32) | 1
}

/// The cell a view word names, or `None` for `nil` or a word from another program.
fn index_of(w: i64) -> Option<usize> {
    usize::try_from((w >> 32) - 1).ok()
}

/// `newView(pub, v)` [8.12]: "create a pair and assign its two ends to the variables".
pub(crate) fn make(owner: usize) -> i64 {
    let mut table = views();
    table.push(Cell {
        owner,
        pending: None,
        current: None,
        number: 0,
        owner_ended: false,
        holders: vec![owner],
    });
    word(table.len() - 1)
}

/// Record that a task was given this view, for clause (d) [8.12].
///
/// Called where a view word crosses into another task: a message at step 5, and a `spawn`
/// argument at step 4. A task already in the set is not added twice -- the clause charges
/// "every task that can reach it", which a second copy of the same word does not change.
pub(crate) fn note_holder(w: i64, slot: usize) {
    let mut table = views();
    let Some(cell) = index_of(w).and_then(|i| table.get_mut(i)) else {
        return;
    };
    if !cell.holders.contains(&slot) {
        cell.holders.push(slot);
    }
}

/// A `publisher` moved into a new task at `spawn` [8.1], [8.12].
///
/// The `publisher` is "the owner's unique end" and it "moves only as a `spawn` argument",
/// so the task that holds it *is* the owner -- and when it moves, the owner moves with it.
/// Both halves matter: `publish` checks the owner, and clause (d) ends the view when the
/// owner ends, which must be the task that actually holds the publishing end.
///
/// The old owner stays a holder. It was given the view at `newView` and may still read
/// through its own `view` end, which is exactly what `run-view-owner-ends` does.
///
/// A word that names no view is ignored: a `File` and a `Listener` move by the same kind
/// and neither is one.
pub(crate) fn move_owner(w: i64, slot: usize) {
    let mut table = views();
    let Some(cell) = index_of(w).and_then(|i| table.get_mut(i)) else {
        return;
    };
    cell.owner = slot;
    if !cell.holders.contains(&slot) {
        cell.holders.push(slot);
    }
}

/// Is this task the owner of the view this word names?
///
/// `publish` is the owner's operation, and the `publisher` end moves only as a `spawn`
/// argument, so a task holding one really is the owner -- but a program can copy the
/// *word*, and the checker's type rules are not the runtime's last line.
fn owned_by(w: i64, slot: usize) -> Option<bool> {
    let table = views();
    Some(table.get(index_of(w)?)?.owner == slot)
}

/// `publish(pub, root)` [8.12]: take the snapshot, to become visible at step 6.
///
/// The copy is made and sealed before anything is charged, because the price is the
/// graph's shape and the graph's shape is the run's -- the same order `send` takes.
/// Returns the units charged to the owner, or `None` if the snapshot could not be made.
pub(crate) fn publish(w: i64, sealed: Sealed) -> bool {
    let mut table = views();
    let Some(cell) = index_of(w).and_then(|i| table.get_mut(i)) else {
        return false;
    };
    // "If a task publishes several times in a round, the last one wins." The one being
    // replaced is *not* given back and *not* uncharged: "Two publishes in one round are
    // both charged until the boundary."
    cell.pending = Some(sealed);
    true
}

/// `latest(v)` [8.12]: the current version's root, and its size, for the reader's charge.
///
/// `None` means "nil before the first one", which is a value and not a failure.
pub(crate) fn latest(w: i64) -> Option<(*mut u8, i64, i64)> {
    let table = views();
    let cell = table.get(index_of(w)?)?;
    let v = cell.current.as_ref()?;
    Some((v.root, v.units, v.objects))
}

/// `version(v)` [8.12]: "the number of the current version; 0 if there is none".
pub(crate) fn number(w: i64) -> Option<i64> {
    let table = views();
    Some(table.get(index_of(w)?)?.number)
}

/// `ended(v)` [8.12]: "true if the owner has ended".
pub(crate) fn owner_has_ended(w: i64) -> Option<bool> {
    let table = views();
    Some(table.get(index_of(w)?)?.owner_ended)
}

/// What `awaitChange(v, seen)` is waiting for, asked once per wake.
pub(crate) enum Change {
    /// The version number is above `seen`: the answer.
    Now(i64),
    /// Nothing newer, and the owner has ended: `DeadTask`.
    Dead,
    /// Nothing newer yet; the owner is alive, so park.
    Wait,
    /// The word names no view: `nil`, which is `NilReference`.
    NoSuchView,
}

/// "block until the version number is above `seen`, and return it ... If the owner has
/// ended and there is nothing newer, it raises `DeadTask`" [8.12].
///
/// The order matters and is the spec's: a reader "woken by the last publish sees that
/// version, and its next `awaitChange` raises `DeadTask`". So a newer version is answered
/// even when the owner has already ended, and only a reader with nothing left to see is
/// refused.
pub(crate) fn change_since(w: i64, seen: i64) -> Change {
    let table = views();
    let Some(cell) = index_of(w).and_then(|i| table.get(i)) else {
        return Change::NoSuchView;
    };
    if cell.number > seen {
        return Change::Now(cell.number);
    }
    if cell.owner_ended {
        return Change::Dead;
    }
    Change::Wait
}

/// Step 3 [8.3]: "their views end."
///
/// Clause (d): "When the owner ends, it adds the size of the last version to those tasks'
/// units allocated since (8.5) and checks the limits at that boundary." The charge is to
/// every holder but the owner itself, whose storage is going away with it.
///
/// Returns the holders to charge and how much, because the registry is not reachable from
/// here without taking a second lock in the other order.
pub(crate) fn end_views_of(owner: usize) -> Vec<(usize, i64)> {
    let mut charges = Vec::new();
    let mut table = views();
    for cell in table.iter_mut() {
        if cell.owner != owner || cell.owner_ended {
            continue;
        }
        cell.owner_ended = true;
        // "a `view` costs 1 plus the units of its last version for every task that can
        // reach it". One for the word itself, which the holder keeps.
        let units = 1 + cell.current.as_ref().map_or(0, |v| v.units);
        for &h in &cell.holders {
            if h != owner {
                charges.push((h, units));
            }
        }
    }
    charges
}

/// Step 6 [8.3]: "Published versions become visible."
///
/// The one place `current` and `number` change, which is what makes a version number a
/// count of *visible* versions. The version it replaces is not freed: see `Copied::seal`.
pub(crate) fn make_versions_visible() {
    let mut table = views();
    for cell in table.iter_mut() {
        let Some(fresh) = cell.pending.take() else {
            continue;
        };
        cell.current = Some(fresh);
        cell.number += 1;
    }
}

/// Has a task's reason to wake arrived? For [8.3] step 10's "a view it reads has changed
/// or ended".
pub(crate) fn has_news(w: i64, seen: i64) -> bool {
    !matches!(change_since(w, seen), Change::Wait)
}

// -- Entry points ---------------------------------------------------------------

/// `newView(pub, v)` -- [8.12]: "create a pair and assign its two ends to the variables
/// `pub` and `v`".
///
/// Both ends are the same word. The two parameters are two places of the caller's, and the
/// call writes the word to each: a `publisher` and a `view` differ in type and in nothing
/// else, exactly as an `inbox` and a `mailbox` do.
///
/// # Safety
/// `pub_` and `view` are places of the caller's for a one-word value (abi §5).
#[unsafe(export_name = "alm.std.newView")]
pub unsafe extern "C" fn new_view(_out: *mut i64, pub_: *mut i64, view: *mut i64) -> i32 {
    if crate::in_share_initializer() {
        // "`newView`, `publish` and `awaitChange` raise `BadContext` in a `share`
        // initializer" [8.12].
        crate::raise(alm_core::Predefined::BadContext);
        return abi::status::RAISED;
    }
    let w = make(crate::own_slot());
    // Sound: two places of the caller's, each for one word.
    unsafe {
        pub_.write(w);
        view.write(w);
    }
    abi::status::OK
}

/// `publish(pub, root)` -- [8.12]: "make the graph reachable from the reference `root` the
/// new version of the view".
///
/// # Safety
/// `pub_` is a place holding a `publisher of R`, `root` a place holding a `ref R`, and
/// `ty` the descriptor of `R` (abi §13).
#[unsafe(export_name = "alm.std.publish")]
pub unsafe extern "C" fn publish_entry(
    _out: *mut i64,
    pub_: *const i64,
    root: *const *mut u8,
    ty: *const crate::TypeDesc,
) -> i32 {
    crate::jitter::perturb();
    if crate::in_share_initializer() {
        crate::raise(alm_core::Predefined::BadContext);
        return abi::status::RAISED;
    }
    // Sound: places of the caller's.
    let w = unsafe { pub_.read() };
    let payload = unsafe { root.read() };
    if w == 0 {
        crate::raise(alm_core::Predefined::NilReference);
        return abi::status::RAISED;
    }
    match owned_by(w, crate::own_slot()) {
        Some(true) => {}
        Some(false) | None => {
            // Not the owner, or not a view at all. Both are a word that cannot be
            // published through, and `NilReference` is what [8.2] gives the same mistake
            // with an inbox.
            crate::raise(alm_core::Predefined::NilReference);
            return abi::status::RAISED;
        }
    }
    // Sound: `payload` is a live object of this task's, or null, and a published graph is a
    // tree for the reason a message's is -- the checker rejects a `tap` in either [8.12].
    let Some(copied) = (unsafe { message::copy(payload, ty) }) else {
        crate::raise(alm_core::Predefined::OutOfMemory);
        return abi::status::RAISED;
    };
    // "`publish` is an allocation: it raises `OutOfMemory` if the owner's live size
    // together with the snapshot would exceed the limit." Charged to the owner's live size
    // and not only to its units allocated since, because the version is held until a newer
    // one is visible.
    let units = copied.units();
    let block = crate::state().block_at_boundary();
    if block.live.saturating_add(units) > block.limit {
        message::discard(copied);
        crate::raise(alm_core::Predefined::OutOfMemory);
        return abi::status::RAISED;
    }
    block.live = block.live.saturating_add(units);
    // "`publish` is priced as a copy of the graph (8.4)", after the walk for the reason
    // `send`'s price is after it.
    let price = copied.price();
    let status = crate::alm_charge(price);
    if status != abi::status::OK {
        crate::state().block_at_boundary().live -= units;
        message::discard(copied);
        return status;
    }
    if !publish(w, copied.seal()) {
        crate::raise(alm_core::Predefined::NilReference);
        return abi::status::RAISED;
    }
    abi::status::OK
}

/// `latest(v)` -- [8.12]: "a read-only reference to the current version, or `nil` before
/// the first one. It is an allocation point (8.5)."
///
/// The reference is shared and not copied: clause (b) charges a reader "the full size of
/// everything it can reach in a version ... as if it held a copy", which is the price of a
/// copy without the copy. So the reader's live size grows by the version's units and the
/// storage is the one every other reader sees.
///
/// # Safety
/// `view` is a place holding a `view of R` and `out` the place for the result.
#[unsafe(export_name = "alm.std.latest")]
pub unsafe extern "C" fn latest_entry(out: *mut *mut u8, view: *const i64) -> i32 {
    // Sound: a place of the caller's.
    let w = unsafe { view.read() };
    if w == 0 {
        crate::raise(alm_core::Predefined::NilReference);
        return abi::status::RAISED;
    }
    let Some(found) = latest(w) else {
        if number(w).is_none() {
            crate::raise(alm_core::Predefined::NilReference);
            return abi::status::RAISED;
        }
        // "or `nil` before the first one": a view with no version yet is not a failure.
        unsafe { out.write(std::ptr::null_mut()) };
        return abi::status::OK;
    };
    let (root, units, objects) = found;
    let block = crate::state().block_at_boundary();
    if block.live.saturating_add(units) > block.limit {
        crate::raise(alm_core::Predefined::OutOfMemory);
        return abi::status::RAISED;
    }
    block.live = block.live.saturating_add(units);
    // An allocation point is priced as a copy of what it makes reachable [8.4], [8.5].
    let price = alm_core::steps::copy_price(objects.max(0) as u64, units.max(0) as u64) as i64;
    let status = crate::alm_charge(price);
    if status != abi::status::OK {
        crate::state().block_at_boundary().live -= units;
        return status;
    }
    // Sound: the caller's place for a reference.
    unsafe { out.write(root) };
    abi::status::OK
}

/// `version(v)` -- [8.12]: "the number of the current version as a `Version`; 0 if there
/// is none".
///
/// # Safety
/// `view` is a place holding a `view of R` and `out` the place for a `ref` to a `fixed`.
#[unsafe(export_name = "alm.std.version")]
pub unsafe extern "C" fn version_entry(out: *mut *mut u8, view: *const i64) -> i32 {
    let w = unsafe { view.read() };
    if w == 0 {
        crate::raise(alm_core::Predefined::NilReference);
        return abi::status::RAISED;
    }
    let Some(n) = number(w) else {
        crate::raise(alm_core::Predefined::NilReference);
        return abi::status::RAISED;
    };
    // `Version` is a library type, `fixed(36, 0)` [8.12], so the result is a decimal
    // object like any other `fixed` value and not a bare word.
    let object = crate::dec::write(&alm_core::decimal::Decimal::from_i64(n));
    if object.is_null() {
        // `write` has already raised `OutOfMemory`: the result is the object, so there was
        // no status for it to return.
        return abi::status::RAISED;
    }
    unsafe { out.write(object) };
    abi::status::OK
}

/// `ended(v)` -- [8.12]: "true if the owner has ended".
///
/// # Safety
/// `view` is a place holding a `view of R` and `out` the place for the `bool`.
#[unsafe(export_name = "alm.std.view$ended")]
pub unsafe extern "C" fn ended_entry(out: *mut i64, view: *const i64) -> i32 {
    let w = unsafe { view.read() };
    if w == 0 {
        crate::raise(alm_core::Predefined::NilReference);
        return abi::status::RAISED;
    }
    let Some(e) = owner_has_ended(w) else {
        crate::raise(alm_core::Predefined::NilReference);
        return abi::status::RAISED;
    };
    unsafe { out.write(i64::from(e)) };
    abi::status::OK
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [8.12] clause (d): "When the owner ends, it adds the size of the last version to
    /// those tasks' units allocated since (8.5) and checks the limits at that boundary",
    /// and "a `view` costs 1 plus the units of its last version for every task that can
    /// reach it".
    ///
    /// The owner is excluded, and that is the part worth a test of its own: the owner's own
    /// storage is going away with it, and charging a task that has ended would put the
    /// program's live size permanently above what it holds. The 1 is the word itself, which
    /// every holder keeps.
    #[test]
    fn ending_an_owner_charges_every_other_holder_one_plus_the_last_version() {
        let w = make(7);
        note_holder(w, 9);
        note_holder(w, 11);
        // A sealed version of 40 units. The root is never dereferenced here -- only its
        // size is read -- so a dangling pointer is sound for this test and nothing else
        // in the module would accept one.
        {
            let mut table = views();
            let cell = table.last_mut().expect("the cell just made");
            cell.current = Some(Sealed {
                root: std::ptr::null_mut(),
                units: 40,
                objects: 3,
            });
            cell.number = 1;
        }
        let mut charges = end_views_of(7);
        charges.sort_unstable();
        assert_eq!(charges, vec![(9, 41), (11, 41)]);
        // "If the owner ends, the last version stays readable and `ended` is true."
        assert_eq!(owner_has_ended(w), Some(true));
        assert!(latest(w).is_some());
        // A second boundary must not charge again: the cell is already ended, and a view
        // whose owner ends twice would double every holder's live size.
        assert!(end_views_of(7).is_empty());
    }

    /// "block until the version number is above `seen` ... If the owner has ended and there
    /// is nothing newer, it raises `DeadTask`" [8.12].
    ///
    /// The order of the two answers is the rule, not the wording's order: "a reader woken by
    /// the last publish sees that version, and its next `awaitChange` raises `DeadTask`", so
    /// a newer version is answered *even once the owner has ended*. Checking `ended` first
    /// would refuse a reader that still had a version coming.
    #[test]
    fn a_newer_version_is_answered_even_once_the_owner_has_ended() {
        let w = make(21);
        assert!(matches!(change_since(w, 0), Change::Wait));
        {
            let mut table = views();
            let cell = table.last_mut().expect("the cell just made");
            cell.number = 5;
            cell.owner_ended = true;
        }
        assert!(matches!(change_since(w, 4), Change::Now(5)));
        assert!(matches!(change_since(w, 5), Change::Dead));
        assert!(matches!(change_since(0, 0), Change::NoSuchView));
    }
}
