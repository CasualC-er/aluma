//! Stage-0 Alúma compiler (ADR-002): `.alm` source to canonical IR.
//!
//! Bracketed section numbers point into `documentation/language_reference.md`.

pub mod ast;
pub mod check;
pub mod consts;
pub mod generic;
pub mod instance;
pub mod lex;
pub mod library;
pub mod load;
pub mod lower;
pub mod parse;
pub mod resolve;
pub mod restrict;
pub mod rounding;
pub mod sig;
pub mod token;
pub mod types;
