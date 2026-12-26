//! Which of `std` the runtime supplies (`abi.md` §12).
//!
//! Some of [9]'s library is written in Alúma (`lib/std/`) and some has to be in the
//! runtime: `writeLine` has to reach a file descriptor, `strInt` has to parse, `random`
//! has to draw. The second kind are **ordinary Alúma procedures implemented in the host
//! language** — mangled as `abi.md` §5 mangles any procedure and following the same
//! convention, so generated code cannot tell them apart.
//!
//! The list is here, in `alm-core`, for the reason the ABI itself is: `almbe` needs it
//! to know that a call to one of these is a call it may emit rather than a dangling
//! symbol, and `almrt` needs it to know what it owes. Two lists would disagree, and the
//! way they would disagree is a link error against a generated name.

/// One procedure `almrt` supplies.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct InRuntime {
    pub name: &'static str,
    /// How many parameters, which is all `almbe` needs: every one is a pointer (§5).
    pub params: u32,
    /// Whether it has a result, so the wrapper knows whether `%out` is used.
    pub result: bool,
}

const fn p(name: &'static str, params: u32, result: bool) -> InRuntime {
    InRuntime {
        name,
        params,
        result,
    }
}

/// The procedures of `std` that `almrt` implements.
///
/// Grows as the phases do; a name absent here is either written in Alúma or not
/// implemented yet, and `almbe` says so rather than emitting a call to nothing.
pub const IN_RUNTIME: &[InRuntime] = &[
    // [9] The overview table.
    p("len", 1, true),
    p("ord", 1, true),
    p("chr", 1, true),
    p("hashInt", 1, true),
    p("hashString", 1, true),
    p("assert", 1, false),
    // [9.2] Text and standard streams, and [9.3]'s `File` parameter on the three of
    // them that take one. [9.3]: "`write(s)` means `write(stdout(), s)` and `readLine()`
    // means `readLine(stdin())`" -- so there is one procedure, not two, and the compiler
    // supplies the stream for the short form. `writeErr` and `writeErrLine` name no file
    // and keep [9.2]'s own shape.
    p("write", 2, false),
    p("writeLine", 2, false),
    p("writeErr", 1, false),
    p("writeErrLine", 1, false),
    p("readLine", 1, true),
    p("intStr", 1, true),
    p("charStr", 1, true),
    p("strInt", 1, true),
    // [9.1] The entry point. `args()` is here and not in `lib/std/`: the command line
    // reaches a program only through the C runtime's `argv`, which no Alúma code can
    // name.
    p("args", 0, true),
    // [8.1], [8.3] Tasks and the round boundary. Here and not in `lib/std/` for the
    // reason `args` is: nothing an Alúma program can write reaches the barrier or makes
    // a thread.
    p("sync", 0, false),
    // `self(queue)` answers "a `mailbox of R` for the task's own inbox" [8.2] and `link(h)`
    // one for a child's [8.10]. Both answer the handle word the argument already holds
    // (abi §12.4), so what they do is check it and charge: [8.4] prices `link` at one step
    // and gives `self` no row at all, which is right -- it computes nothing.
    p("self", 1, true),
    p("link", 1, true),
    // `replyTo(queue, n)` always arrives with both arguments: [8.2] makes `replyTo(queue)`
    // the one-answer case, and lowering supplies the 1 rather than the runtime guessing.
    p("replyTo", 2, true),
    // The handle operations of [8.10], all one-argument. `cancel`, `disown` and `awaitEnd`
    // answer nothing; `ended`, `closing` and `failed` answer a `bool`.
    p("cancel", 1, false),
    p("disown", 1, false),
    p("awaitEnd", 1, false),
    // Not written in any program: the backend emits it in front of a procedure's deferred
    // calls, so that a task body's own run after everything it started has ended [8.11].
    p("endChildren", 0, false),
    p("ended", 1, true),
    p("closing", 1, true),
    p("failed", 1, true),
    // `spawn` is **not** here. It is realized by an instruction (ir §3.9) and its callee is
    // declared by the backend by hand, because its parameters are not all pointers: the
    // inbox flag and the argument count are immediates, where abi §5 passes every Alúma
    // parameter as a pointer to a place. A row here would declare it with the wrong
    // signature and the mismatch would show as a wrong value, not as an error.
    // `send` and `receive` take the message type's descriptor as a trailing argument, so
    // their parameter counts here are one more than the source writes. `supplied` is what
    // `almbe` asks before emitting a call, and these two are emitted from their own
    // instructions rather than from a `Call`, so the count is only ever used to declare
    // them (abi §12, §13).
    p("send", 3, false),
    p("receive", 3, true),
    // `await` is `receive` that waits [8.2]. A second symbol rather than a flag, because a
    // flag would be an immediate among the pointers abi §5 passes and the declaration
    // could not then be the ordinary one.
    p("await", 3, true),
    // `answer(r, m)` is `send` through a reply [8.2], so it takes the descriptor too.
    p("answer", 3, false),
    // [8.12] Views. `newView(pub, v)` writes both of its arguments, so both are places
    // the way every abi §5 parameter is, and the call answers nothing. `publish` takes the
    // published type's descriptor as a trailing argument for the reason `send` does: the
    // snapshot is the same walk as a message copy (abi §13).
    p("newView", 2, false),
    p("publish", 3, false),
    p("latest", 1, true),
    p("version", 1, true),
    p("awaitChange", 2, true),
    // [9.5] Numbers. The bit and wrap operations are `int`-only by the section's own
    // table, so none of them is one of [9]'s polymorphic built-ins.
    p("band", 2, true),
    p("bor", 2, true),
    p("bxor", 2, true),
    p("bnot", 1, true),
    p("shl", 2, true),
    p("shr", 2, true),
    p("rotl", 2, true),
    p("rotr", 2, true),
    p("wrapAdd", 2, true),
    p("wrapSub", 2, true),
    p("wrapMul", 2, true),
    p("gcd", 2, true),
    // [9.6] Time and randomness. `now` and `round` take nothing; `sleep`, `sleepRounds`
    // and `random` take one argument each. `round` answers a `Round` and `now` an `int`,
    // which is why one is a reference result and the other a word -- abi §5 passes both as
    // a pointer to the caller's place, so the signature does not distinguish them.
    p("now", 0, true),
    p("sleep", 1, false),
    p("round", 0, true),
    p("sleepRounds", 1, false),
    p("random", 1, true),
    // [9.3] Files and bytes.
    p("open", 2, true),
    p("close", 1, false),
    p("stdin", 0, true),
    p("stdout", 0, true),
    p("stderr", 0, true),
    p("readBytes", 2, true),
    p("writeBytes", 2, false),
    p("exists", 1, true),
    p("delete", 1, false),
    p("rename", 2, false),
    p("mkdir", 1, false),
    p("list", 1, true),
];

/// The `std` procedures the runtime supplies that **only the compiler emits**.
///
/// [9.5]'s numeric names are "polymorphic built-ins checked by the compiler" [9], and
/// several of them need something the source text does not write. `min(a, b)` on `fixed`
/// gives "the larger scale of its operands" [9.5], which is a third argument by the time
/// the runtime sees it; `floor`, `ceiling` and `truncate` differ only in a rounding
/// direction, which is one procedure and a mode.
///
/// Giving those a public name would make `std` answer to names [9] does not define, and
/// `almc` would then have to reproduce each one. So every name here contains `$`, which
/// no Alúma identifier can contain [2]: generated code calls them and a program cannot.
///
/// Every one has a result, because every one of them computes a number or a string.
pub const EMITTED: &[InRuntime] = &[
    // [9.5] `int` forms. The result of each is an `int`.
    p("int$abs", 1, true),
    p("int$min", 2, true),
    p("int$max", 2, true),
    p("int$sign", 1, true),
    p("int$power", 2, true),
    // [9.5] `fixed` forms. `whole` is `floor`, `ceiling` and `truncate`, which differ
    // only in which way they round; its second argument is the mode.
    p("fixed$abs", 1, true),
    p("fixed$min", 3, true),
    p("fixed$max", 3, true),
    p("fixed$sign", 1, true),
    p("fixed$units", 1, true),
    p("fixed$whole", 2, true),
    // [8.12] `ended(v)`. A *second* symbol, not `ended(h)` with another argument type: the
    // two answer questions about different things, and the word they are given is read
    // against different tables, so one symbol would have to guess which was written. Only
    // the compiler knows, from the argument's type, and it emits the name to match -- which
    // is exactly what an emitted helper is for.
    p("view$ended", 1, true),
    // `fromUnits(n, k)` [9.5], and the `int`-to-`fixed` conversion that [7.4]'s "an
    // `int` counts as scale 0" needs, which is the same procedure with `k` of 0.
    p("fixed$fromUnits", 2, true),
    // [9.2] `fixedStr` and `strFixed`. `parse` takes the scale, and the `rounded` flag
    // of the statement, because [7.4] makes `strFixed` a rounding step.
    p("fixed$str", 1, true),
    p("fixed$parse", 3, true),
    // [9.3]'s timeout reads. `readLine(f, timeout)` and `readBytes(f, n, timeout)` are
    // the same reads "with a time limit in milliseconds", and a limit of "no limit" is
    // not a value a program can pass: every negative one raises `NegativeSize`, so there
    // is no number left to mean it. A second symbol says it instead of a sentinel.
    p("file$readLine", 2, true),
    p("file$readBytes", 3, true),
];

/// Is this a `std` procedure the runtime supplies?
pub fn in_runtime(name: &str) -> Option<InRuntime> {
    IN_RUNTIME.iter().copied().find(|l| l.name == name)
}

/// Is this a symbol the runtime defines at all — a library procedure, or one of the
/// compiler-emitted helpers?
///
/// What `almbe` asks before emitting a call, since both kinds are ordinary procedures
/// by the time they are called (abi §5). The checker and lowering ask `in_runtime`
/// instead: only the public names are callable from source.
pub fn supplied(name: &str) -> Option<InRuntime> {
    in_runtime(name).or_else(|| EMITTED.iter().copied().find(|l| l.name == name))
}

/// The module every one of them belongs to [4.1].
pub const MODULE: &str = "std";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_has_no_duplicates() {
        let mut names: Vec<&str> = IN_RUNTIME.iter().chain(EMITTED).map(|l| l.name).collect();
        names.sort_unstable();
        let before = names.len();
        names.dedup();
        assert_eq!(names.len(), before, "a name is listed twice");
    }

    #[test]
    fn lookup_finds_what_the_list_holds_and_nothing_else() {
        // Two, not one: [9.3] gives `writeLine` a `File`, and the one-argument form is
        // the compiler supplying `stdout()`.
        assert_eq!(in_runtime("writeLine").map(|l| l.params), Some(2));
        assert_eq!(in_runtime("writeLine").map(|l| l.result), Some(false));
        assert_eq!(in_runtime("writeErrLine").map(|l| l.params), Some(1));
        // Written in Alúma [9.4], so not the runtime's to supply.
        assert_eq!(in_runtime("concat"), None);
        assert_eq!(in_runtime("start"), None);
    }

    /// `abi.md` §12.1 is normative, so the table is read from it rather than restated:
    /// the symbol and how many arguments it takes after `%out`. A helper added to one
    /// and not the other is a link error against a generated name, which is the failure
    /// this file exists to prevent.
    #[test]
    fn the_emitted_helpers_match_the_document() {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../documentation/abi.md");
        let doc = std::fs::read_to_string(&path).expect("documentation/abi.md");
        let from = doc
            .find("### 12.1")
            .expect("abi.md §12.1, the emitted helpers");
        let mut documented: Vec<(String, usize)> = Vec::new();
        let mut started = false;
        for line in doc[from..].lines().skip(1) {
            if !line.starts_with('|') {
                if started {
                    break;
                }
                continue;
            }
            let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
            if cells.iter().all(|c| c.bytes().all(|b| b == b'-')) {
                started = true;
                continue;
            }
            if !started {
                continue; // the header row
            }
            // A row may name two symbols that take the same arguments — `min` and `max`.
            let args = cells[1].split(',').count();
            for symbol in cells[0].split(',') {
                let name = symbol.trim().trim_matches('`');
                let name = name
                    .strip_prefix("alm.std.")
                    .unwrap_or_else(|| panic!("{name} is not mangled as abi §5 mangles one"));
                documented.push((name.to_owned(), args));
            }
        }
        let mut listed: Vec<(String, usize)> = EMITTED
            .iter()
            .map(|l| (l.name.to_owned(), l.params as usize))
            .collect();
        documented.sort();
        listed.sort();
        assert_eq!(listed, documented, "§12.1 and `EMITTED` disagree");
    }

    /// The point of the `$`: an emitted helper is not a library name, so a program
    /// cannot call one. `supplied` sees both, because `almbe` has to emit calls to both.
    #[test]
    fn an_emitted_helper_is_not_callable_from_source() {
        for l in EMITTED {
            assert_eq!(
                in_runtime(l.name),
                None,
                "{} is callable from source",
                l.name
            );
            assert!(supplied(l.name).is_some(), "{} is not supplied", l.name);
            assert!(
                l.name.contains('$'),
                "{} could be written as an identifier",
                l.name
            );
        }
        for l in IN_RUNTIME {
            assert!(!l.name.contains('$'), "{} is not writable", l.name);
        }
    }
}
