//! A small writer for textual LLVM IR (ADR-001).
//!
//! Deliberately thin: it tracks the next SSA number and appends lines. There is no
//! value model and no type checking here, because the thing that checks the output is
//! `llvm-as`, which is the real grammar and is tested against two versions (plan §7).
//!
//! Emission stays inside a conservative subset of the IR language, as ADR-001 requires:
//! opaque pointers, no typed GEP sources, no attribute groups, nothing that moved
//! between LLVM releases. The cost of that discipline is a little verbosity here and no
//! version-sniffing anywhere.

use std::fmt::Write as _;

/// An SSA value: `%0`, `%1`, … Register numbering is per function and LLVM requires it
/// to be dense and in order, which is the one invariant this type exists to keep.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Reg(pub u32);

impl std::fmt::Display for Reg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "%{}", self.0)
    }
}

/// The text of one module, built up line by line.
#[derive(Default)]
pub struct Module {
    head: String,
    body: String,
    next: u32,
}

impl Module {
    pub fn new() -> Module {
        Module::default()
    }

    /// A line in the module's head: a target line, a declaration, a global.
    pub fn global(&mut self, line: impl AsRef<str>) {
        self.head.push_str(line.as_ref());
        self.head.push('\n');
    }

    /// A line in a function body, indented.
    pub fn line(&mut self, line: impl AsRef<str>) {
        let _ = writeln!(self.body, "  {}", line.as_ref());
    }

    /// A line at the left margin: `define`, `}`, a block label.
    pub fn flush_left(&mut self, line: impl AsRef<str>) {
        self.body.push_str(line.as_ref());
        self.body.push('\n');
    }

    /// The next SSA register of the function being written.
    pub fn reg(&mut self) -> Reg {
        let r = Reg(self.next);
        self.next += 1;
        r
    }

    /// Start a function's register numbering.
    ///
    /// LLVM numbers unnamed parameters and the entry block from the same counter, so a
    /// function with `n` parameters starts its own values at `n + 1`: the entry block
    /// itself takes a number. Getting this wrong is the single most common way to write
    /// an `.ll` file that is grammatical and rejected.
    pub fn begin_function(&mut self, params: u32) {
        self.next = params + 1;
    }

    pub fn finish(self) -> String {
        let mut out = self.head;
        out.push('\n');
        out.push_str(&self.body);
        out
    }
}

/// Escape a string for an LLVM `c"..."` constant, and append the terminating NUL.
///
/// LLVM counts bytes, not characters, and `\xx` is its only escape. Alúma source is
/// UTF-8 [2] and a snippet can hold any of it, so this escapes by byte.
pub fn c_string(text: &str) -> (String, usize) {
    let mut out = String::new();
    for b in text.bytes() {
        match b {
            b'\\' => out.push_str("\\5C"),
            b'"' => out.push_str("\\22"),
            0x20..=0x7e => out.push(b as char),
            other => {
                let _ = write!(out, "\\{other:02X}");
            }
        }
    }
    out.push_str("\\00");
    (out, text.len() + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_start_after_the_parameters() {
        // A function's parameters and its entry block share LLVM's unnamed-value
        // counter, so `define i32 @f(ptr %0, ptr %1)` has `%2` for the entry block and
        // `%3` for the first instruction.
        let mut m = Module::new();
        m.begin_function(2);
        assert_eq!(m.reg().to_string(), "%3");
        assert_eq!(m.reg().to_string(), "%4");
    }

    #[test]
    fn a_c_string_is_escaped_by_byte_and_nul_terminated() {
        let (text, len) = c_string("a\"b\\c");
        assert_eq!(text, "a\\22b\\5Cc\\00");
        assert_eq!(len, 6);

        // A snippet can hold any UTF-8 [2], and LLVM counts bytes.
        let (text, len) = c_string("réf");
        assert_eq!(text, "r\\C3\\A9f\\00");
        assert_eq!(len, 5);

        // A newline cannot reach a snippet (ir.md §6.2 collapses whitespace) but can
        // reach a string literal, which is a constant of the program.
        let (text, _) = c_string("a\nb");
        assert_eq!(text, "a\\0Ab\\00");
    }
}
