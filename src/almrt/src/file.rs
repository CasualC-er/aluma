//! Files and the standard streams [9.3].
//!
//! A `File` is a "predefined opaque reference type" whose zero value is `nil`, so it is
//! one word in a place like any reference. It is **not** a pointer: it is
//! `(index << 32) | generation` into this task's file table, the same split `abi.md` §11
//! gives a tap, and for the same reason. [9.3] requires that "using a file after `close`
//! raises `IOError`", and a table slot has to be reusable or a loop of `open`/`close`
//! grows it without bound while the task's open files stay at one. A bare index cannot
//! have both: the reused slot would make a stale `File` name whichever file arrived
//! next, and the program would read somebody else's bytes instead of hearing `IOError`.
//! The generation is what separates the two occupants.
//!
//! The table is a process-wide `static` for the same reason the object table is: Phase 4
//! has one task. [9.3]'s "a `File` belongs to one task" and the per-task `--handles`
//! limit are enforced against it as written, and it moves into the task block with the
//! scheduler in Phase 6.

use std::io::{BufRead, Write};

use alm_core::abi;

use crate::text;

/// What a table entry is actually attached to.
///
/// The standard streams are entries like any other, rather than a special case beside
/// the table, because [9.3] makes them so: `stdout()` answers "this task's handle" and
/// `write(s)` "means `write(stdout(), s)`". Two mechanisms would mean two buffers, and
/// then the order in which `write(s)` and `write(stdout(), s)` reach the terminal would
/// depend on which one a program happened to use.
enum Backing {
    Stdin,
    Stdout,
    Stderr,
    /// A file on disk. Buffered on the read side so that `readLine` and `readBytes` can
    /// be mixed on one file [9.3] without either losing bytes the other read ahead.
    Disk(std::io::BufReader<std::fs::File>),
}

/// One file of the task's table.
pub(crate) struct Entry {
    /// Which occupant of this slot. Starts at 1, so that 0 is never a live file and the
    /// zero word is `nil`.
    generation: i64,
    /// `None` once closed, which is how a stale `File` is told from a live one even
    /// before the slot is reused.
    backing: Option<Backing>,
    /// Writes, held until the round boundary [9.3].
    out: Vec<u8>,
    /// A write that failed at a boundary, owed to "the same task's next operation on
    /// that file, or ... `close`" [9.3].
    failed: bool,
    /// When this file was opened, which is the order [9.3] closes them in at task end.
    /// Slots are reused, so the index is not that order.
    order: u64,
}

/// This task's file table (ADR-017). [9.3]: "A `File` belongs to one task."
fn files() -> &'static mut Vec<Entry> {
    &mut crate::state().files
}

/// The counter that gives each open its order, which is the order [9.3] closes them in.
fn opened() -> &'static mut u64 {
    &mut crate::state().opened
}

/// Index 0, 1 and 2 of the table, in the order [9.3] names them.
const STDIN: usize = 0;
const STDOUT: usize = 1;
const STDERR: usize = 2;

/// Make sure the three standard streams are in the table.
///
/// Lazily rather than from `main`, because the runtime's own tests have no `main` and
/// `write` has to work in them too -- and because a program that never writes should not
/// pay for a table it never looks at.
fn ensure_standard() {
    let table = files();
    if !table.is_empty() {
        return;
    }
    for backing in [Backing::Stdin, Backing::Stdout, Backing::Stderr] {
        let order = *opened();
        *opened() += 1;
        table.push(Entry {
            generation: 1,
            backing: Some(backing),
            out: Vec::new(),
            failed: false,
            order,
        });
    }
}

/// The word a program holds for the file at `index`.
fn word(index: usize, generation: i64) -> i64 {
    ((index as i64 + 1) << abi::object::GENERATION_BITS) | generation
}

/// The slot a `File` word names, if it is still that file.
///
/// `Err` carries the exception already raised: [9.3] gives `nil` to `NilReference` and a
/// closed file to `IOError`, which are different enough that the caller must not merge
/// them.
fn slot(file: i64) -> Result<usize, i32> {
    if file == 0 {
        crate::raise(alm_core::Predefined::NilReference);
        return Err(abi::status::RAISED);
    }
    let index = (file >> abi::object::GENERATION_BITS) - 1;
    let generation = file & ((1 << abi::object::GENERATION_BITS) - 1);
    ensure_standard();
    let table = files();
    let live = usize::try_from(index)
        .ok()
        .and_then(|i| table.get(i).map(|e| (i, e)))
        .is_some_and(|(_, e)| e.generation == generation && e.backing.is_some());
    if !live {
        // Any word that is not a live file of this task: closed, never opened, or a
        // slot that has moved on to its next occupant. [9.3] names one outcome for the
        // case it describes -- "using a file after `close` raises `IOError`" -- and a
        // forged word is not a case the language can reach.
        crate::raise(alm_core::Predefined::IOError);
        return Err(abi::status::RAISED);
    }
    Ok(index as usize)
}

/// Charge one step per byte that crosses the boundary [9.3], then answer the status.
///
/// [9.3]: "A byte costs one step." It cannot mean byte *arithmetic*, which [8.4]'s table
/// prices as free along with `int`'s, so what is left is the byte crossing the boundary.
/// Text pays it too: [9.3] puts text and byte operations on one file, the text ones
/// differing only in that they "decode and encode UTF-8", and the work either does is
/// proportional to the bytes, which is [8.4]'s stated reason for charging anything at
/// all ("anything that loops is charged").
///
/// Charged *after* the transfer, because [8.4] says "an operation cannot be interrupted:
/// if it costs more than the budget left, it completes and the balance goes negative".
/// So the bytes are already written when `--strict-steps` raises `OutOfSteps` here.
fn charge_bytes(n: usize) -> i32 {
    crate::alm_charge(i64::try_from(n).unwrap_or(i64::MAX))
}

/// Take the deferred write failure [9.3] owes this operation, if there is one.
fn owed(index: usize) -> Option<i32> {
    let entry = files().get_mut(index)?;
    if !entry.failed {
        return None;
    }
    // Cleared as it is reported: [9.3] makes the failure reach "the ... next operation on
    // that file, or ... `close`", which is one operation and not every operation after.
    entry.failed = false;
    crate::raise(alm_core::Predefined::IOError);
    Some(abi::status::RAISED)
}

// -- The boundary --------------------------------------------------------------

/// Write every buffer out, in the order the files were opened [9.3], [8.3].
///
/// Called at a round boundary and before the program exits. A failure is not raised from
/// here -- there is no operation to raise from, the task may not even be running -- it is
/// recorded on the entry and [9.3] delivers it to "the same task's next operation on that
/// file, or ... `close`".
pub(crate) fn flush() {
    ensure_standard();
    flush_table(files());
}

/// Step 1 of the boundary [8.3]: "Buffered output is written in task-number order."
///
/// Reaches every task's buffers through the registry rather than through `files()`,
/// because `files()` asks for *this thread's* task and the thread running the steps is
/// whichever one arrived at the gate last. Which thread that is depends on timing, and
/// ADR-017 rule 2 is what makes reading all of them sound: every task is parked.
///
/// The order is the task's number and not the registry's index. They agree today, since
/// numbers are handed out in creation order, but step 1 names the number and a task that
/// ends will one day leave a hole in the registry.
pub(crate) fn flush_at_boundary() {
    let mut tasks: Vec<(i64, &'static mut crate::TaskState)> = crate::registry_at_boundary()
        .map(|state| (state.block_at_boundary().number, state))
        .collect();
    tasks.sort_by_key(|(number, _)| *number);
    for (_, state) in tasks {
        flush_table(state.files_at_boundary());
    }
}

/// Close one task's files from the boundary, for [8.11]'s backstop.
///
/// `close_all` does this for the task's own thread; a stopped task has no thread that will
/// ever run again, so the runtime does it instead -- "The runtime closes its files and
/// listeners and ends its publishers". Flushed first, in the order the files were opened,
/// because closing is still the last write [9.3].
pub(crate) fn close_table_at_boundary(table: &mut [Entry]) {
    flush_table(table);
    let mut order: Vec<usize> = (0..table.len()).collect();
    order.sort_by_key(|i| table[*i].order);
    for index in order {
        if let Some(entry) = table.get_mut(index) {
            entry.backing = None;
        }
    }
}

/// Write out one table's buffers, in the order its files were opened [9.3].
fn flush_table(table: &mut [Entry]) {
    let mut order: Vec<usize> = (0..table.len()).collect();
    order.sort_by_key(|i| table[*i].order);
    for index in order {
        flush_one_in(table, index);
    }
}

/// Write one file's buffer out, recording a failure on its own entry.
///
/// `close` flushes through here and not through `flush`, because closing one file is not
/// a round boundary: [9.3] writes buffers "at the end of the round", and a task that
/// closes `f2` while `f1` is still open and buffered has not reached one. Flushing
/// everything would put `f1`'s bytes on the disk early, where another process reading
/// that file -- or the program failing right after -- can tell the difference.
fn flush_one(index: usize) {
    flush_one_in(files(), index);
}

/// The flush itself, against a table the caller names.
fn flush_one_in(table: &mut [Entry], index: usize) {
    // Nothing buffered is nothing to report. The test is here and not in `flush`'s loop
    // because `close` comes through too: `close(stdin())` with an empty buffer would
    // otherwise take the `Stdin` arm below, be recorded as a failed write, and raise
    // `IOError` from a close that had nothing to write.
    if table[index].out.is_empty() {
        return;
    }
    let bytes = std::mem::take(&mut table[index].out);
    let failed = match table[index].backing.as_mut() {
        Some(Backing::Stdout) => {
            let mut out = std::io::stdout();
            out.write_all(&bytes).and_then(|()| out.flush()).is_err()
        }
        Some(Backing::Stderr) => {
            let mut err = std::io::stderr();
            err.write_all(&bytes).and_then(|()| err.flush()).is_err()
        }
        // A read-mode file: the write fails at the fd, which is the point. [9.3]
        // gives no exception for writing to a file opened for reading, and [7.5]
        // makes `IOError` "any other file or stream failure".
        Some(Backing::Stdin) => true,
        Some(Backing::Disk(reader)) => {
            let file = reader.get_mut();
            file.write_all(&bytes).and_then(|()| file.flush()).is_err()
        }
        // Closed with bytes still buffered cannot happen: `close` flushes first.
        None => false,
    };
    if failed {
        table[index].failed = true;
    }
}

/// Close this task's files, in the order they were opened [9.3].
///
/// "A task's files are closed, in the order opened, when the task ends." The standard
/// streams are in that list and are closed with the rest: the task that ends here is the
/// program, and `flush` has already run by then.
pub(crate) fn close_all() {
    flush();
    let table = files();
    let mut order: Vec<usize> = (0..table.len()).collect();
    order.sort_by_key(|i| table[*i].order);
    for index in order {
        if let Some(entry) = table.get_mut(index) {
            entry.backing = None;
        }
    }
}

// -- Entry points (abi §12) -----------------------------------------------------

/// `stdin()`, `stdout()`, `stderr()` -- "this task's handles for the standard streams".
macro_rules! stream {
    ($symbol:literal, $rust:ident, $index:expr) => {
        /// # Safety
        /// `out` is the caller's place for the result, as `abi.md` §5 lays one out.
        #[unsafe(export_name = $symbol)]
        pub unsafe extern "C" fn $rust(out: *mut i64) -> i32 {
            ensure_standard();
            let generation = files()[$index].generation;
            unsafe { out.write(word($index, generation)) };
            abi::status::OK
        }
    };
}

stream!("alm.std.stdin", stdin, STDIN);
stream!("alm.std.stdout", stdout, STDOUT);
stream!("alm.std.stderr", stderr, STDERR);

/// The integers `almc0` lowers `ModeRead`, `ModeWrite` and `ModeAppend` to.
///
/// They are not values a program can compute: [9.3] writes them at the call site and the
/// compiler recognises them there, the way it recognises a rounding mode [9.5]. So the
/// numbering is private between `almc0` and here, and `alm_core::abi` holds it.
fn options_for(mode: i64) -> Option<std::fs::OpenOptions> {
    let mut options = std::fs::OpenOptions::new();
    match mode {
        abi::mode::READ => options.read(true),
        // "truncate or create" [9.3].
        abi::mode::WRITE => options.write(true).create(true).truncate(true),
        abi::mode::APPEND => options.append(true).create(true),
        _ => return None,
    };
    Some(options)
}

/// Which exception an OS failure is [7.5], [9.3].
fn failure(error: &std::io::Error) -> alm_core::Predefined {
    match error.kind() {
        std::io::ErrorKind::NotFound => alm_core::Predefined::FileNotFound,
        std::io::ErrorKind::PermissionDenied => alm_core::Predefined::PermissionDenied,
        _ => alm_core::Predefined::IOError,
    }
}

/// `open(path, mode)` [9.3].
///
/// # Safety
/// `path` is a place holding a `ref array of char` and `mode` a place holding an `int`,
/// as `abi.md` §5 and §11 lay them out.
#[unsafe(export_name = "alm.std.open")]
pub unsafe extern "C" fn open(out: *mut i64, path: *const *const u8, mode: *const i64) -> i32 {
    let name = match unsafe { text::text_or_raise(path.read()) } {
        Ok(t) => t,
        Err(status) => return status,
    };
    if unsafe { mode.read() } != abi::mode::READ && crate::share::refused() {
        // "It can also call ... the reading operations (`open` for reading, `readLine`,
        // `readBytes`, `close`, `stdin`, `exists`, `list`)" [4.2], so `open` is refused by
        // its mode and not by its name: an initializer that reads a table out of a file is
        // exactly what [4.2] means a `share` to be for.
        return abi::status::RAISED;
    }
    let Some(options) = options_for(unsafe { mode.read() }) else {
        // Unreachable from a well-formed program: the compiler writes the mode. A bad
        // one is a broken artifact, not a program error, and `IOError` is the honest
        // answer rather than opening the file some other way.
        crate::raise(alm_core::Predefined::IOError);
        return abi::status::RAISED;
    };
    // An `open` is an outside event: it "blocks the task and completes in the first
    // round in which its result is available" [9.3]. The boundary is crossed before the
    // file is touched, for the reason `readLine` crosses it first -- a prompt written in
    // this round reaches the terminal before the program waits on the disk.
    crate::park_as(crate::sched::Parked::Outside);
    ensure_standard();
    let table = files();
    // [9.3]: "The number of open files and sockets of a task is limited by `--handles`,
    // and exceeding it raises `IOError`" -- the *open* files, so a closed slot does not
    // count against it even while the slot is still in the table.
    let open_now = table.iter().filter(|e| e.backing.is_some()).count();
    if open_now as i64 >= crate::option("handles") {
        crate::raise(alm_core::Predefined::IOError);
        return abi::status::RAISED;
    }
    let handle = match options.open(&name) {
        Ok(f) => f,
        Err(e) => {
            crate::raise(failure(&e));
            return abi::status::RAISED;
        }
    };
    let backing = Some(Backing::Disk(std::io::BufReader::new(handle)));
    let order = *opened();
    *opened() += 1;
    // A free slot before a fresh one, so the table is bounded by the files open at once
    // rather than by the files ever opened -- the same reason the object table reuses a
    // handle (abi §11). The generation moved on at the `close`, so a stale `File` for
    // this slot already names a generation no live file has.
    let index = table.iter().position(|e| e.backing.is_none());
    let (index, generation) = match index {
        Some(i) => {
            table[i].backing = backing;
            table[i].out.clear();
            table[i].failed = false;
            table[i].order = order;
            (i, table[i].generation)
        }
        None => {
            table.push(Entry {
                generation: 1,
                backing,
                out: Vec::new(),
                failed: false,
                order,
            });
            (table.len() - 1, 1)
        }
    };
    unsafe { out.write(word(index, generation)) };
    abi::status::OK
}

/// `close(f)` -- "close the file, flushing buffered output" [9.3].
///
/// # Safety
/// `f` is a place holding a `File`, as `abi.md` §5 lays one out.
#[unsafe(export_name = "alm.std.close")]
pub unsafe extern "C" fn close(_out: *mut u8, f: *const i64) -> i32 {
    let index = match slot(unsafe { f.read() }) {
        Ok(i) => i,
        Err(status) => return status,
    };
    // Flushed before the slot is given up, because [9.3] makes `close` the last place a
    // failed write can be reported: "A write that fails then is reported by raising
    // `IOError` from the same task's next operation on that file, or from `close`."
    // This file's buffer only -- see `flush_one`.
    flush_one(index);
    let owed = owed(index);
    let table = files();
    table[index].backing = None;
    // The generation moves on **at the close**, so the word the program still holds
    // names a generation this slot no longer has, whether or not it is ever reused.
    table[index].generation += 1;
    owed.unwrap_or(abi::status::OK)
}

/// Append `bytes` to a file's buffer [9.3]: "Writes are buffered".
fn buffer_write(index: usize, bytes: &[u8]) -> i32 {
    // "Writes (including standard output) ... raise `BadContext`" [4.2]. Here and not at
    // each of the five entry points that write, because all five end here -- and a guard
    // per entry point is a guard a sixth would be written without.
    if crate::share::refused() {
        return abi::status::RAISED;
    }
    if let Some(status) = owed(index) {
        return status;
    }
    files()[index].out.extend_from_slice(bytes);
    charge_bytes(bytes.len())
}

/// `write(f, s)` and `writeLine(f, s)` [9.3].
macro_rules! file_writer {
    ($symbol:literal, $rust:ident, $newline:expr) => {
        /// # Safety
        /// `f` is a place holding a `File` and `s` a place holding a `ref array of
        /// char`, as `abi.md` §5 and §11 lay them out.
        #[unsafe(export_name = $symbol)]
        pub unsafe extern "C" fn $rust(_out: *mut u8, f: *const i64, s: *const *const u8) -> i32 {
            let index = match slot(unsafe { f.read() }) {
                Ok(i) => i,
                Err(status) => return status,
            };
            let text = match unsafe { text::text_or_raise(s.read()) } {
                Ok(t) => t,
                Err(status) => return status,
            };
            let mut bytes = text.into_bytes();
            if $newline {
                bytes.push(b'\n');
            }
            buffer_write(index, &bytes)
        }
    };
}

file_writer!("alm.std.write", write_file, false);
file_writer!("alm.std.writeLine", write_line_file, true);

/// `writeErr(s)` and `writeErrLine(s)` [9.2], which name no file.
///
/// [9.2] gives these two their own names rather than defining them as `write(stderr(),
/// s)`, so they stay their own procedures -- but their bytes go into the same buffer
/// `stderr()` names, because a program that uses both must not see them reordered.
pub(crate) fn write_standard(err: bool, bytes: &[u8]) -> i32 {
    ensure_standard();
    buffer_write(if err { STDERR } else { STDOUT }, bytes)
}

/// How long a read may wait [9.3].
#[derive(Clone, Copy)]
enum Deadline {
    /// The untimed forms: the read "blocks the task and completes in the first round in
    /// which its result is available" [9.3], however many rounds that takes.
    Forever,
    /// "a time limit in milliseconds; `Timeout` is raised if nothing arrives in time".
    Within(u64),
}

impl Deadline {
    /// The limit a program wrote, or the exception it is.
    fn of(milliseconds: i64) -> Result<Self, i32> {
        if milliseconds < 0 {
            // "a negative limit raises `NegativeSize`" [9.3].
            crate::raise(alm_core::Predefined::NegativeSize);
            return Err(abi::status::RAISED);
        }
        Ok(Self::Within(milliseconds as u64))
    }
}

/// Read from a file's backing, or the exception the failure is.
fn read_from(index: usize, take: Take, deadline: Deadline) -> Result<Vec<u8>, i32> {
    // A read is an outside event [9.3]: it "blocks the task and completes in the first
    // round in which its result is available", so the boundary is crossed before the
    // bytes are asked for -- which also puts a prompt written in this round on the
    // terminal before the program waits on the answer.
    crate::park_as(crate::sched::Parked::Outside);
    // The limit is applied before the read and not around it, because the read itself is
    // what would have to be interrupted and [8.4] says an operation cannot be: "if it
    // costs more than the budget left, it completes". `Timeout` is therefore raised for a
    // read that has nothing waiting when the limit expires -- which is what [9.3] says it
    // is for, "if nothing arrives in time" -- and a read that has begun runs to its end.
    if let Deadline::Within(milliseconds) = deadline
        && !wait_for_input(index, milliseconds)
    {
        crate::raise(alm_core::Predefined::Timeout);
        return Err(abi::status::RAISED);
    }
    let table = files();
    let mut bytes = Vec::new();
    let result = match table[index].backing.as_mut() {
        // A write-mode file: the read fails at the fd. As with a write to a read-mode
        // file, [9.3] names no exception of its own and [7.5] makes `IOError` "any other
        // file or stream failure".
        Some(Backing::Stdout | Backing::Stderr) | None => {
            Err(std::io::Error::from(std::io::ErrorKind::InvalidInput))
        }
        Some(Backing::Stdin) => take.from(&mut std::io::stdin().lock(), &mut bytes),
        Some(Backing::Disk(reader)) => take.from(reader, &mut bytes),
    };
    match result {
        Ok(()) => Ok(bytes),
        Err(e) => {
            crate::raise(failure(&e));
            Err(abi::status::RAISED)
        }
    }
}

/// Is there anything to read within `milliseconds`?
///
/// `true` for a file on disk without asking: a regular file is always ready, and a read
/// at its end answers `nil` rather than waiting, so a timeout on one can only ever expire
/// against something that was going to answer immediately.
///
/// For the standard streams this polls the descriptor. Polling and not a blocking read
/// with a socket timeout, because `Stdin` is shared with the rest of the runtime and a
/// consumed byte cannot be put back: the question "is anything waiting" has to be asked
/// without taking anything.
fn wait_for_input(index: usize, milliseconds: u64) -> bool {
    use std::os::fd::AsRawFd;
    let fd = match files()[index].backing.as_ref() {
        Some(Backing::Stdin) => std::io::stdin().as_raw_fd(),
        // A regular file, or a stream that is not a source: ready, and the read itself
        // answers.
        Some(Backing::Disk(_) | Backing::Stdout | Backing::Stderr) | None => return true,
    };
    // `poll(2)` through `libc` is not available here -- the runtime has no dependency
    // and `std` exposes no readiness test -- so the wait is a bounded sleep that checks
    // the one thing `std` does answer: whether a non-blocking read would find bytes.
    // With the scheduler this becomes the round boundary's own wait (Phase 6), which is
    // where [9.3]'s "the round in which its result is available" belongs.
    let until = std::time::Instant::now() + std::time::Duration::from_millis(milliseconds);
    loop {
        if ready_to_read(fd) {
            return true;
        }
        if std::time::Instant::now() >= until {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// Would a read of `fd` find a byte without blocking?
fn ready_to_read(fd: std::os::fd::RawFd) -> bool {
    // Asked with `select(2)`'s shape, built by hand: a one-descriptor set and a zero
    // timeout. `std` has no readiness test and the runtime has no `libc` dependency, so
    // the syscall is made directly.
    //
    // Not available without `libc`, so this is the one place the runtime asks the kernel
    // through a raw `extern`. The declaration matches `poll(2)`'s, which takes a count
    // and a timeout in milliseconds and needs no descriptor-set bitmap.
    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }
    unsafe extern "C" {
        fn poll(fds: *mut PollFd, nfds: u64, timeout: i32) -> i32;
    }
    // `POLLIN`, which is 1 on every platform this targets (x86-64 Linux, ADR-003).
    let mut one = PollFd {
        fd,
        events: 1,
        revents: 0,
    };
    // Sound: one descriptor, a count of one, and a zero timeout, which does not block.
    let n = unsafe { poll(&raw mut one, 1, 0) };
    // A failure is treated as ready, so that the read reports the real error rather than
    // this reporting `Timeout` for something that is not one.
    n != 0
}

/// What a read is after: a line, or at most `n` bytes.
enum Take {
    Line,
    Bytes(usize),
}

impl Take {
    fn from(&self, source: &mut dyn BufRead, into: &mut Vec<u8>) -> std::io::Result<()> {
        match self {
            Self::Line => source.read_until(b'\n', into).map(|_| ()),
            Self::Bytes(n) => {
                // Grown as the bytes arrive, never sized to `n` up front. "Up to `n`
                // bytes" [9.3] makes `readBytes(f, maxint)` on a one-byte file a legal
                // call that answers one byte, and reserving `n` for it asked the
                // allocator for 9.2 exabytes -- which is `handle_alloc_error` and an
                // aborted process, not the `OutOfMemory` [8.5] requires, and for sizes
                // that do fit it let a task take memory `--memory` never saw.
                const CHUNK: usize = 64 * 1024;
                // `read` alone may answer fewer bytes than asked for even with more to
                // come, which would make `readBytes(f, 4096)` answer a short array at an
                // arbitrary boundary. [9.3]'s "up to `n` bytes" means up to end of file,
                // not up to whatever one syscall gave.
                let mut filled = 0;
                while filled < *n {
                    let want = (*n - filled).min(CHUNK);
                    into.resize(filled + want, 0);
                    match source.read(&mut into[filled..]) {
                        Ok(0) => break,
                        Ok(got) => filled += got,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(e) => {
                            into.truncate(filled);
                            return Err(e);
                        }
                    }
                }
                into.truncate(filled);
                Ok(())
            }
        }
    }
}

/// `readLine(f)` [9.3] -- the text read, on any `File`.
///
/// # Safety
/// `out` is the caller's place for the result and `f` a place holding a `File`.
#[unsafe(export_name = "alm.std.readLine")]
pub unsafe extern "C" fn read_line_file(out: *mut *mut u8, f: *const i64) -> i32 {
    unsafe { read_line_within(out, f, Deadline::Forever) }
}

/// `readLine(f, timeout)` [9.3] -- the same read "with a time limit in milliseconds".
///
/// # Safety
/// As `read_line_file`, with `timeout` a place holding an `int`.
#[unsafe(export_name = "alm.std.file$readLine")]
pub unsafe extern "C" fn read_line_timeout(
    out: *mut *mut u8,
    f: *const i64,
    timeout: *const i64,
) -> i32 {
    match Deadline::of(unsafe { timeout.read() }) {
        Ok(deadline) => unsafe { read_line_within(out, f, deadline) },
        Err(status) => status,
    }
}

/// # Safety
/// As `read_line_file`.
unsafe fn read_line_within(out: *mut *mut u8, f: *const i64, deadline: Deadline) -> i32 {
    let index = match slot(unsafe { f.read() }) {
        Ok(i) => i,
        Err(status) => return status,
    };
    if let Some(status) = owed(index) {
        return status;
    }
    let mut bytes = match read_from(index, Take::Line, deadline) {
        Ok(b) => b,
        Err(status) => return status,
    };
    let read = bytes.len();
    if read == 0 {
        // End of input: `nil`, which is how a program sees it -- there is no separate
        // end-of-file test [9.2].
        unsafe { out.write(std::ptr::null_mut()) };
        return abi::status::OK;
    }
    // "without its terminator (`\n` or `\r\n`)": the `\r` goes only when it is there, so
    // a lone `\r` inside the line survives. Trimmed as bytes, which is the same cut --
    // neither terminator can be part of a multi-byte sequence.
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
    let status = unsafe { stdlib::answer_string(out, &line) };
    if status != abi::status::OK {
        return status;
    }
    // The bytes that crossed the boundary, terminator included: the program does not see
    // the `\n`, but reading it was the work.
    charge_bytes(read)
}

/// The descriptor of a `ref array of byte`: one byte an element [7.3].
///
/// Built here for the reason the `String` descriptor is built in `text.rs` -- an array
/// the *runtime* makes has no site in the program whose type could be read -- and
/// `element_bytes == 1` is what makes [8.4] price it at an eighth of a unit.
struct Shared<T>(T);
unsafe impl<T> Sync for Shared<T> {}
static BYTES: Shared<crate::TypeDesc> = Shared(crate::TypeDesc {
    // Kind 0: a `byte` holds no references, so a release frees the object and walks
    // nothing.
    kind: 0,
    element_bytes: 1,
    units: 0,
    count: 0,
    members: std::ptr::null(),
});

/// The descriptor every runtime-made `ref array of byte` is allocated against.
pub(crate) fn byte_array_type() -> *const crate::TypeDesc {
    &BYTES.0
}

/// `readBytes(f, n)` -- "up to `n` bytes as a `ref array of byte`, or `nil` at end of
/// file" [9.3].
///
/// # Safety
/// `out` is the caller's place for the result, `f` a place holding a `File` and `n` a
/// place holding an `int`.
#[unsafe(export_name = "alm.std.readBytes")]
pub unsafe extern "C" fn read_bytes(out: *mut *mut u8, f: *const i64, n: *const i64) -> i32 {
    unsafe { read_bytes_within(out, f, n, Deadline::Forever) }
}

/// `readBytes(f, n, timeout)` [9.3].
///
/// # Safety
/// As `read_bytes`, with `timeout` a place holding an `int`.
#[unsafe(export_name = "alm.std.file$readBytes")]
pub unsafe extern "C" fn read_bytes_timeout(
    out: *mut *mut u8,
    f: *const i64,
    n: *const i64,
    timeout: *const i64,
) -> i32 {
    match Deadline::of(unsafe { timeout.read() }) {
        Ok(deadline) => unsafe { read_bytes_within(out, f, n, deadline) },
        Err(status) => status,
    }
}

/// # Safety
/// As `read_bytes`.
unsafe fn read_bytes_within(
    out: *mut *mut u8,
    f: *const i64,
    n: *const i64,
    deadline: Deadline,
) -> i32 {
    let index = match slot(unsafe { f.read() }) {
        Ok(i) => i,
        Err(status) => return status,
    };
    let wanted = unsafe { n.read() };
    if wanted < 0 {
        // [9.3] names `NegativeSize` for a negative *timeout*; [7.5] gives it to "a
        // negative length or count" generally, and a count of bytes is one.
        crate::raise(alm_core::Predefined::NegativeSize);
        return abi::status::RAISED;
    }
    if let Some(status) = owed(index) {
        return status;
    }
    let take = Take::Bytes(usize::try_from(wanted).unwrap_or(usize::MAX));
    let bytes = match read_from(index, take, deadline) {
        Ok(b) => b,
        Err(status) => return status,
    };
    if bytes.is_empty() {
        // End of file, as `readLine` answers it. A request for zero bytes answers `nil`
        // too: there is nothing else it could answer, and [9.3] gives no other outcome.
        unsafe { out.write(std::ptr::null_mut()) };
        return abi::status::OK;
    }
    // Sound: the descriptor is a constant of exactly this shape and the length is the
    // count of bytes read.
    let object = unsafe { crate::alm_new(byte_array_type(), bytes.len() as i64) };
    if object.is_null() {
        // `OutOfMemory` already raised: `alm_new`'s result is the object and it has no
        // status to return (abi §11).
        return abi::status::RAISED;
    }
    // Sound: `bytes.len()` elements of one byte each, which is what was allocated.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), object, bytes.len()) };
    unsafe { out.write(object) };
    charge_bytes(bytes.len())
}

/// `writeBytes(f, a)` -- "write the elements of the `ref array of byte` `a`" [9.3].
///
/// # Safety
/// `f` is a place holding a `File` and `a` a place holding a `ref array of byte`, as
/// `abi.md` §5 and §11 lay them out.
#[unsafe(export_name = "alm.std.writeBytes")]
pub unsafe extern "C" fn write_bytes(_out: *mut u8, f: *const i64, a: *const *const u8) -> i32 {
    let index = match slot(unsafe { f.read() }) {
        Ok(i) => i,
        Err(status) => return status,
    };
    let array = unsafe { a.read() };
    // `nil` writes nothing rather than raising, for the reason `write` of a `nil`
    // `String` writes nothing: a reference that names nothing has no elements, and
    // `NilReference` is for reaching *through* a reference [7.5], which this is not.
    if array.is_null() {
        return buffer_write(index, &[]);
    }
    let length = unsafe { array.sub(abi::object::PREFIX as usize).cast::<i64>().read() };
    let length = usize::try_from(length).unwrap_or(0);
    // Sound: `length` elements of one byte each, as `abi.md` §11 lays out a `ref array
    // of byte`.
    let bytes = unsafe { std::slice::from_raw_parts(array, length) };
    buffer_write(index, bytes)
}

// -- Paths (abi §12) ------------------------------------------------------------

/// The path argument of a path operation, having crossed the round boundary.
///
/// [9.3]: "`exists`, `delete`, `rename`, `mkdir` and `list` work on paths, not on open
/// files, and like reads are outside events that block the task until they complete."
/// So the boundary is crossed here, once, before the filesystem is touched.
///
/// # Safety
/// `path` is a place holding a `ref array of char`.
unsafe fn path_arg(path: *const *const u8) -> Result<std::path::PathBuf, i32> {
    let name = unsafe { text::text_or_raise(path.read()) }?;
    crate::park_as(crate::sched::Parked::Outside);
    Ok(std::path::PathBuf::from(name))
}

/// Report an OS failure, or `OK` [9.3].
fn done(result: std::io::Result<()>) -> i32 {
    match result {
        Ok(()) => abi::status::OK,
        Err(e) => {
            crate::raise(failure(&e));
            abi::status::RAISED
        }
    }
}

/// `exists(path)` -- "true if a file or directory of that name exists" [9.3].
///
/// # Safety
/// `out` is the caller's place for a `bool` and `path` a place holding a `String`.
#[unsafe(export_name = "alm.std.exists")]
pub unsafe extern "C" fn exists(out: *mut i64, path: *const *const u8) -> i32 {
    let path = match unsafe { path_arg(path) } {
        Ok(p) => p,
        Err(status) => return status,
    };
    // `try_exists` and not `exists`: the second answers false for a path the task may
    // not look at, which [9.3] gives `PermissionDenied` and not `false`.
    match path.try_exists() {
        Ok(there) => {
            unsafe { out.write(i64::from(there)) };
            abi::status::OK
        }
        Err(e) => {
            crate::raise(failure(&e));
            abi::status::RAISED
        }
    }
}

/// `delete(path)` -- "delete a file or an empty directory; `FileNotFound` if absent"
/// [9.3].
///
/// # Safety
/// As `exists`, with no result.
#[unsafe(export_name = "alm.std.delete")]
pub unsafe extern "C" fn delete(_out: *mut u8, path: *const *const u8) -> i32 {
    if crate::share::refused() {
        return abi::status::RAISED;
    }
    let path = match unsafe { path_arg(path) } {
        Ok(p) => p,
        Err(status) => return status,
    };
    // A directory first only if it *is* one: `remove_file` on a directory and
    // `remove_dir` on a file both fail, and which error they give varies by platform,
    // so the kind is settled here rather than by trying both and guessing from the
    // second failure. A missing path falls through to `remove_file`, whose `NotFound`
    // is [9.3]'s `FileNotFound`.
    let directory = path.symlink_metadata().is_ok_and(|m| m.is_dir());
    done(if directory {
        std::fs::remove_dir(&path)
    } else {
        std::fs::remove_file(&path)
    })
}

/// `rename(from, to)` -- "rename a file or directory, replacing an existing file named
/// `to`" [9.3].
///
/// # Safety
/// `from` and `to` are places holding `String`s.
#[unsafe(export_name = "alm.std.rename")]
pub unsafe extern "C" fn rename(
    _out: *mut u8,
    from: *const *const u8,
    to: *const *const u8,
) -> i32 {
    if crate::share::refused() {
        return abi::status::RAISED;
    }
    // Both strings read before the boundary is crossed, so the operation blocks once.
    let source = match unsafe { text::text_or_raise(from.read()) } {
        Ok(t) => t,
        Err(status) => return status,
    };
    let target = match unsafe { text::text_or_raise(to.read()) } {
        Ok(t) => t,
        Err(status) => return status,
    };
    crate::park_as(crate::sched::Parked::Outside);
    // `fs::rename` replaces an existing file, which is what [9.3] asks for.
    done(std::fs::rename(source, target))
}

/// `mkdir(path)` -- "create one directory whose parent exists; `IOError` if it exists
/// already" [9.3].
///
/// # Safety
/// As `exists`, with no result.
#[unsafe(export_name = "alm.std.mkdir")]
pub unsafe extern "C" fn mkdir(_out: *mut u8, path: *const *const u8) -> i32 {
    if crate::share::refused() {
        return abi::status::RAISED;
    }
    let path = match unsafe { path_arg(path) } {
        Ok(p) => p,
        Err(status) => return status,
    };
    // `create_dir`, not `create_dir_all`: "create **one** directory whose parent
    // exists", and a missing parent is a failure the program hears about rather than a
    // tree the runtime builds behind it. An existing path gives `AlreadyExists`, which
    // `failure` maps to `IOError` -- exactly what [9.3] asks for.
    done(std::fs::create_dir(&path))
}

/// `list(path)` -- "the entry names of a directory as a `ref array of String`, sorted by
/// code point, without `.` and `..`; `FileNotFound` if absent" [9.3].
///
/// # Safety
/// `out` is the caller's place for a `ref array of String` and `path` a place holding a
/// `String`.
#[unsafe(export_name = "alm.std.list")]
pub unsafe extern "C" fn list(out: *mut *mut u8, path: *const *const u8) -> i32 {
    let path = match unsafe { path_arg(path) } {
        Ok(p) => p,
        Err(status) => return status,
    };
    let entries = match std::fs::read_dir(&path) {
        Ok(e) => e,
        Err(e) => {
            crate::raise(failure(&e));
            return abi::status::RAISED;
        }
    };
    let mut names: Vec<String> = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                crate::raise(failure(&e));
                return abi::status::RAISED;
            }
        };
        // A name that is not UTF-8 is not a name this language can hold: a `String` is
        // code points [7.3], and [7.5] gives "bytes read as text are not valid UTF-8" to
        // `BadEncoding`. Skipping it would hide a file from a program that can see it in
        // a shell.
        match entry.file_name().into_string() {
            Ok(name) => names.push(name),
            Err(_) => {
                crate::raise(alm_core::Predefined::BadEncoding);
                return abi::status::RAISED;
            }
        }
    }
    // "sorted by code point": Rust's `str` ordering is by code point, and `read_dir`
    // gives no order of its own -- it is the directory's, which differs between
    // filesystems and would make a conforming program's output depend on the disk.
    //
    // `.` and `..` are not in `read_dir`'s answer to begin with, so there is nothing to
    // remove; the sentence is satisfied, not implemented.
    names.sort_unstable();
    unsafe { stdlib::answer_strings(out, &names) }
}

use crate::stdlib;

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> crate::tests::Alone {
        let held = crate::tests::alone();
        crate::task().limit = 1 << 20;
        crate::task().steps = 1 << 20;
        crate::task().inflight = -1;
        // Each test starts from an empty table: these are `static`s, as the object
        // table is, and a test that opened a file would otherwise leave it open for
        // the next one.
        files().clear();
        *opened() = 0;
        held
    }

    fn raised() -> Option<alm_core::Predefined> {
        let inflight = crate::task().inflight;
        (inflight >= 0).then(|| alm_core::Predefined::ALL[inflight as usize])
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join("almrt-file-tests");
        let _ = std::fs::create_dir_all(&dir);
        dir.join(name)
    }

    fn string(text: &str) -> *mut u8 {
        text::new(text)
    }

    fn open_at(path: &std::path::Path, mode: i64) -> Result<i64, alm_core::Predefined> {
        let name = string(path.to_str().expect("a UTF-8 scratch path"));
        let mut file: i64 = 0;
        let status = unsafe { open(&mut file, &name.cast_const(), &mode) };
        let answer = if status == abi::status::OK {
            Ok(file)
        } else {
            Err(raised().expect("a raise behind a RAISED status"))
        };
        let mut place = name;
        unsafe { crate::alm_release(&mut place, text::string_type()) };
        crate::task().inflight = -1;
        answer
    }

    /// A write, a close, a reopen, and the bytes are on the disk [9.3].
    ///
    /// The round trip rather than an inspection of the buffer, because "Writes are
    /// buffered and are written in task order at the end of the round" is a statement
    /// about where the bytes end up, and a test of the buffer alone passes just as well
    /// when `flush` never writes anything.
    #[test]
    fn a_written_file_comes_back_with_what_was_written() {
        let _held = ready();
        let path = scratch("round-trip.txt");
        let _ = std::fs::remove_file(&path);

        let file = open_at(&path, abi::mode::WRITE).expect("the file opened for writing");
        let text = string("hello");
        assert_eq!(
            unsafe { write_line_file(std::ptr::null_mut(), &file, &text.cast_const()) },
            abi::status::OK
        );
        let mut place = text;
        unsafe { crate::alm_release(&mut place, text::string_type()) };
        assert_eq!(
            unsafe { close(std::ptr::null_mut(), &file) },
            abi::status::OK
        );
        assert_eq!(
            std::fs::read_to_string(&path).expect("the file is there"),
            "hello\n"
        );

        let back = open_at(&path, abi::mode::READ).expect("the file opened for reading");
        let mut line: *mut u8 = std::ptr::null_mut();
        assert_eq!(unsafe { read_line_file(&mut line, &back) }, abi::status::OK);
        assert_eq!(unsafe { text::read(line) }.as_deref(), Some("hello"));
        let mut place = line;
        unsafe { crate::alm_release(&mut place, text::string_type()) };
        // And the next read is `nil`: end of file [9.2].
        let mut end: *mut u8 = std::ptr::null_mut();
        assert_eq!(unsafe { read_line_file(&mut end, &back) }, abi::status::OK);
        assert!(end.is_null(), "end of file answers nil");
        assert_eq!(
            unsafe { close(std::ptr::null_mut(), &back) },
            abi::status::OK
        );
        let _ = std::fs::remove_file(&path);
    }

    /// "Using a file after `close` raises `IOError`, and using `nil` raises
    /// `NilReference`" [9.3] -- including after the slot has been reused.
    ///
    /// The reuse is the half a plain index cannot answer: with no generation the stale
    /// word names whichever file arrived in the slot next, and the program reads
    /// somebody else's bytes in silence instead of hearing `IOError`.
    #[test]
    fn a_closed_file_is_io_error_even_once_its_slot_is_taken_again() {
        let _held = ready();
        let first = scratch("stale-first.txt");
        let second = scratch("stale-second.txt");
        std::fs::write(&first, "first\n").expect("the scratch file");
        std::fs::write(&second, "second\n").expect("the scratch file");

        let stale = open_at(&first, abi::mode::READ).expect("the first file opened");
        assert_eq!(
            unsafe { close(std::ptr::null_mut(), &stale) },
            abi::status::OK
        );
        let fresh = open_at(&second, abi::mode::READ).expect("the second file opened");
        assert_eq!(
            stale >> abi::object::GENERATION_BITS,
            fresh >> abi::object::GENERATION_BITS,
            "the closed slot came back"
        );
        assert_ne!(stale, fresh, "and names a different occupant");

        let mut line: *mut u8 = std::ptr::null_mut();
        assert_eq!(
            unsafe { read_line_file(&mut line, &stale) },
            abi::status::RAISED
        );
        assert_eq!(raised(), Some(alm_core::Predefined::IOError));
        crate::task().inflight = -1;

        // And `nil` is the other outcome, not the same one.
        let nil: i64 = 0;
        assert_eq!(
            unsafe { read_line_file(&mut line, &nil) },
            abi::status::RAISED
        );
        assert_eq!(raised(), Some(alm_core::Predefined::NilReference));
        crate::task().inflight = -1;

        assert_eq!(
            unsafe { close(std::ptr::null_mut(), &fresh) },
            abi::status::OK
        );
        let _ = std::fs::remove_file(&first);
        let _ = std::fs::remove_file(&second);
    }

    /// `open` of a file that is not there is `FileNotFound`, not `IOError` [9.3], [7.5].
    #[test]
    fn a_missing_file_is_file_not_found() {
        let _held = ready();
        let path = scratch("not-here-at-all.txt");
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            open_at(&path, abi::mode::READ),
            Err(alm_core::Predefined::FileNotFound)
        );
    }

    /// "The number of open files and sockets of a task is limited by `--handles`, and
    /// exceeding it raises `IOError`" [9.3].
    ///
    /// A *closed* file does not count against it even while its slot is still in the
    /// table, which is why the loop closes one and opens again at the end: the limit is
    /// on files open at once, and a program that opens and closes in a loop must not
    /// run out.
    #[test]
    fn more_open_files_than_handles_allows_is_io_error() {
        let _held = ready();
        let path = scratch("handles.txt");
        std::fs::write(&path, "x\n").expect("the scratch file");
        // The three standard streams are open files of this task too.
        let room = crate::option("handles") as usize - 3;
        let mut held = Vec::new();
        for _ in 0..room {
            held.push(open_at(&path, abi::mode::READ).expect("room for this one"));
        }
        assert_eq!(
            open_at(&path, abi::mode::READ),
            Err(alm_core::Predefined::IOError),
            "one past the limit"
        );
        let last = held.pop().expect("at least one open file");
        assert_eq!(
            unsafe { close(std::ptr::null_mut(), &last) },
            abi::status::OK
        );
        assert!(
            open_at(&path, abi::mode::READ).is_ok(),
            "a closed file does not count against the limit"
        );
        let _ = std::fs::remove_file(&path);
    }

    /// Buffers reach the file in the order the files were opened [9.3], [8.3].
    ///
    /// "Writes are buffered and are written in task order at the end of the round." Two
    /// `ModeAppend` handles on **one path** make that order observable: each flush
    /// appends at the end, so the bytes in the file are the order `flush` visited the
    /// entries in. The close and reopen in the middle is what makes the question real --
    /// slots are reused, so the handle opened last has the *lower* table index, and
    /// walking the table in index order would put its bytes first.
    #[test]
    fn buffers_are_written_in_the_order_the_files_were_opened() {
        let _held = ready();
        let path = scratch("open-order.txt");
        let _ = std::fs::remove_file(&path);

        let throwaway = open_at(&path, abi::mode::APPEND).expect("opened");
        let earlier = open_at(&path, abi::mode::APPEND).expect("opened");
        assert_eq!(
            unsafe { close(std::ptr::null_mut(), &throwaway) },
            abi::status::OK
        );
        let later = open_at(&path, abi::mode::APPEND).expect("opened");
        assert!(
            later >> abi::object::GENERATION_BITS < earlier >> abi::object::GENERATION_BITS,
            "the reused slot gave the later open the lower index"
        );

        for (file, text) in [(later, "later"), (earlier, "earlier")] {
            let s = string(text);
            assert_eq!(
                unsafe { write_file(std::ptr::null_mut(), &file, &s.cast_const()) },
                abi::status::OK
            );
            let mut place = s;
            unsafe { crate::alm_release(&mut place, text::string_type()) };
        }

        flush();
        assert_eq!(
            std::fs::read_to_string(&path).expect("the file is there"),
            "earlierlater",
            "open order, not table order -- and not the order the writes were made in"
        );

        for file in [earlier, later] {
            assert_eq!(
                unsafe { close(std::ptr::null_mut(), &file) },
                abi::status::OK
            );
        }
        let _ = std::fs::remove_file(&path);
    }

    /// A write that fails at the boundary reaches the next operation on that file, and
    /// then stops [9.3].
    ///
    /// Arranged by writing to a file opened for reading: the buffer takes the bytes, and
    /// the fd refuses them at the boundary, which is exactly the shape [9.3] describes --
    /// "A write that fails then is reported by raising `IOError` from the same task's
    /// next operation on that file, or from `close`."
    #[test]
    fn a_failed_write_is_owed_to_one_later_operation() {
        let _held = ready();
        let path = scratch("deferred.txt");
        std::fs::write(&path, "x\n").expect("the scratch file");
        let file = open_at(&path, abi::mode::READ).expect("opened for reading");

        let text = string("nope");
        assert_eq!(
            unsafe { write_file(std::ptr::null_mut(), &file, &text.cast_const()) },
            abi::status::OK,
            "the write itself only buffers"
        );
        let mut place = text;
        unsafe { crate::alm_release(&mut place, text::string_type()) };

        flush();
        let mut line: *mut u8 = std::ptr::null_mut();
        assert_eq!(
            unsafe { read_line_file(&mut line, &file) },
            abi::status::RAISED,
            "the next operation on that file carries it"
        );
        assert_eq!(raised(), Some(alm_core::Predefined::IOError));
        crate::task().inflight = -1;

        // Once, not for ever: the failure was delivered and the file still works.
        assert_eq!(unsafe { read_line_file(&mut line, &file) }, abi::status::OK);
        assert_eq!(unsafe { text::read(line) }.as_deref(), Some("x"));
        let mut place = line;
        unsafe { crate::alm_release(&mut place, text::string_type()) };
        assert_eq!(
            unsafe { close(std::ptr::null_mut(), &file) },
            abi::status::OK
        );
        let _ = std::fs::remove_file(&path);
    }

    /// `close(f)` writes `f`'s buffer and nobody else's [9.3].
    ///
    /// Closing one file is not a round boundary — [9.3] writes buffers "at the end of the
    /// round" — so a task that closes `f2` while `f1` is still open and buffered has not
    /// reached one, and `f1`'s bytes must still be in its buffer. Another process reading
    /// that file, or the program failing right after, is what can tell the difference,
    /// and this test stands in for both by looking at the disk directly.
    #[test]
    fn closing_one_file_does_not_flush_another() {
        let _held = ready();
        let staying = scratch("close-scope-open.txt");
        let closing = scratch("close-scope-closed.txt");
        let _ = std::fs::remove_file(&staying);
        let _ = std::fs::remove_file(&closing);

        let open = open_at(&staying, abi::mode::WRITE).expect("opened");
        let shut = open_at(&closing, abi::mode::WRITE).expect("opened");
        for (file, what) in [(open, "still open"), (shut, "about to close")] {
            let text = string(what);
            assert_eq!(
                unsafe { write_file(std::ptr::null_mut(), &file, &text.cast_const()) },
                abi::status::OK
            );
            let mut place = text;
            unsafe { crate::alm_release(&mut place, text::string_type()) };
        }

        assert_eq!(
            unsafe { close(std::ptr::null_mut(), &shut) },
            abi::status::OK
        );
        assert_eq!(
            std::fs::read_to_string(&closing).expect("the closed file"),
            "about to close",
            "its own buffer went out"
        );
        assert_eq!(
            std::fs::read_to_string(&staying).expect("the open file"),
            "",
            "and the other file's did not: no boundary has been crossed"
        );

        // The boundary is what writes it.
        flush();
        assert_eq!(
            std::fs::read_to_string(&staying).expect("the open file"),
            "still open"
        );
        assert_eq!(
            unsafe { close(std::ptr::null_mut(), &open) },
            abi::status::OK
        );
        let _ = std::fs::remove_file(&staying);
        let _ = std::fs::remove_file(&closing);
    }

    /// `close` of a stream with nothing buffered does not report a failed write [9.3].
    ///
    /// `close(stdin())` is legal and writes nothing. While `flush` filtered empty buffers
    /// and `close` did not, closing it took the write path against a read-only stream,
    /// recorded a failure and raised `IOError` from a close that had nothing to write.
    #[test]
    fn closing_a_stream_with_an_empty_buffer_is_not_a_failed_write() {
        let _held = ready();
        ensure_standard();
        let word = word(STDIN, files()[STDIN].generation);
        assert_eq!(
            unsafe { close(std::ptr::null_mut(), &word) },
            abi::status::OK
        );
        assert_eq!(raised(), None);
    }

    /// The task ending closes every file it still has, flushing each [9.3].
    ///
    /// "A task's files are closed, in the order opened, when the task ends. The files a
    /// task owns include the ones it was given." The flush is the half that matters to a
    /// program: a buffer dropped instead of written is a file that is silently empty, and
    /// the close is what keeps `--handles` from being spent by a task that never tidied
    /// up. The standard streams are in that list -- every corpus program's own output is
    /// on the terminal because this ran.
    #[test]
    fn the_task_ending_flushes_and_closes_every_file() {
        let _held = ready();
        let path = scratch("task-end.txt");
        let _ = std::fs::remove_file(&path);

        let file = open_at(&path, abi::mode::WRITE).expect("opened");
        let text = string("left open");
        assert_eq!(
            unsafe { write_line_file(std::ptr::null_mut(), &file, &text.cast_const()) },
            abi::status::OK
        );
        let mut place = text;
        unsafe { crate::alm_release(&mut place, text::string_type()) };
        assert_eq!(
            std::fs::read_to_string(&path).expect("the file exists"),
            "",
            "buffered, not written"
        );

        close_all();
        assert_eq!(
            std::fs::read_to_string(&path).expect("the file exists"),
            "left open\n",
            "the task ending wrote it"
        );
        assert!(
            files().iter().all(|e| e.backing.is_none()),
            "and nothing is left open, the standard streams included"
        );
        // And the word the program still holds is no longer a live file.
        let mut line: *mut u8 = std::ptr::null_mut();
        assert_eq!(
            unsafe { read_line_file(&mut line, &file) },
            abi::status::RAISED
        );
        assert_eq!(raised(), Some(alm_core::Predefined::IOError));
        crate::task().inflight = -1;
        let _ = std::fs::remove_file(&path);
    }

    /// A source that stays open and silent is not ready, and one with a byte waiting is
    /// [9.3].
    ///
    /// This is what `Timeout` rests on: "`Timeout` is raised if nothing arrives in time",
    /// so the question is whether anything is waiting, asked without taking it. A
    /// connected socket with nothing sent is the only such source a test can make in
    /// process -- a pipe needs `libc` and a disk file is always ready, which is itself
    /// why a timeout on one can never expire.
    #[test]
    fn readiness_tells_a_silent_source_from_one_with_a_byte_waiting() {
        use std::io::Write as _;
        use std::os::fd::AsRawFd as _;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let address = listener.local_addr().expect("its address");
        let mut sender = std::net::TcpStream::connect(address).expect("connected");
        let (receiver, _) = listener.accept().expect("accepted");

        assert!(
            !ready_to_read(receiver.as_raw_fd()),
            "open and silent is not ready"
        );
        sender.write_all(b"x").expect("sent");
        sender.flush().expect("flushed");
        // The byte has to cross the loopback, which is not instant.
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !ready_to_read(receiver.as_raw_fd()) && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(
            ready_to_read(receiver.as_raw_fd()),
            "a byte waiting is ready"
        );
    }

    /// "a negative limit raises `NegativeSize`" [9.3], and zero is not negative.
    ///
    /// Zero is the boundary worth pinning: a limit of nothing is a legal limit that
    /// expires at once, not a bad argument.
    #[test]
    fn a_negative_limit_is_negative_size_and_zero_is_a_limit() {
        let _held = ready();
        assert!(matches!(Deadline::of(0), Ok(Deadline::Within(0))));
        assert!(matches!(Deadline::of(5), Ok(Deadline::Within(5))));
        assert!(Deadline::of(-1).is_err());
        assert_eq!(raised(), Some(alm_core::Predefined::NegativeSize));
        crate::task().inflight = -1;
    }

    /// "A byte costs one step" [9.3], and the charge is the bytes, not the operation.
    #[test]
    fn every_byte_written_costs_a_step() {
        let _held = ready();
        let path = scratch("steps.txt");
        let _ = std::fs::remove_file(&path);
        let file = open_at(&path, abi::mode::WRITE).expect("opened");
        // `open` parks, which refreshes the budget, so the baseline is taken after it.
        let before = crate::task().steps;
        let text = string("hello");
        assert_eq!(
            unsafe { write_line_file(std::ptr::null_mut(), &file, &text.cast_const()) },
            abi::status::OK
        );
        let mut place = text;
        unsafe { crate::alm_release(&mut place, text::string_type()) };
        assert_eq!(
            before - crate::task().steps,
            6,
            "five characters and the newline"
        );
        assert_eq!(
            unsafe { close(std::ptr::null_mut(), &file) },
            abi::status::OK
        );
        let _ = std::fs::remove_file(&path);
    }
}
