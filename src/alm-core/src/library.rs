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
    // [9.2] Text and standard streams.
    p("write", 1, false),
    p("writeLine", 1, false),
    p("writeErr", 1, false),
    p("writeErrLine", 1, false),
    p("readLine", 0, true),
    p("intStr", 1, true),
    p("charStr", 1, true),
    p("strInt", 1, true),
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
];

/// Is this a `std` procedure the runtime supplies?
pub fn in_runtime(name: &str) -> Option<InRuntime> {
    IN_RUNTIME.iter().copied().find(|l| l.name == name)
}

/// The module every one of them belongs to [4.1].
pub const MODULE: &str = "std";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_has_no_duplicates() {
        let mut names: Vec<&str> = IN_RUNTIME.iter().map(|l| l.name).collect();
        names.sort_unstable();
        let before = names.len();
        names.dedup();
        assert_eq!(names.len(), before, "a name is listed twice");
    }

    #[test]
    fn lookup_finds_what_the_list_holds_and_nothing_else() {
        assert_eq!(in_runtime("writeLine").map(|l| l.params), Some(1));
        assert_eq!(in_runtime("writeLine").map(|l| l.result), Some(false));
        // Written in Alúma [9.4], so not the runtime's to supply.
        assert_eq!(in_runtime("concat"), None);
        assert_eq!(in_runtime("start"), None);
    }
}
