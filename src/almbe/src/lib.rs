//! `almbe`: canonical IR to textual LLVM IR to a linked binary (ADR-001).
//!
//! The backend emits **text** and drives `clang` as a subprocess rather than linking
//! `libLLVM`, because linking it would make `almbe` unportable to Alúma forever: the
//! language has no foreign-function mechanism at all, and none is deferred. A program
//! that writes a text file is a program Alúma can be (ADR-001).
//!
//! `documentation/abi.md` is normative for everything here; `alm_core::abi` holds the
//! constants, so this crate never spells an offset of its own.

pub mod ll;
pub mod llvm;

pub use llvm::emit;
