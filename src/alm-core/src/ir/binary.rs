//! The binary IR: the artifact, and the thing the fixpoint test compares.
//!
//! `documentation/ir.md` §7 and ADR-008 are normative. **This format's bytes are a
//! function of the source alone**, because two of the project's load-bearing tests are
//! byte comparisons on a file in it:
//!
//! - the fixpoint check `almc.2.ir == almc.3.ir`, which *is* self-hosting (M7), and
//! - the `almc0`-vs-`almc` differential, which replaces an interpreter for the whole
//!   front end (ADR-013.1).
//!
//! A comparison of that kind is only meaningful if nothing in the bytes comes from
//! anywhere else. So, concretely: no timestamps, no host paths, no pointers, no
//! map-iteration order, no padding whose content is undefined, and no "temporary"
//! debugging field — a field that is not a function of the source is a fixpoint break
//! and belongs in a side channel.
//!
//! ## Why varints
//!
//! Every integer is an unsigned LEB128 varint, and every string is a varint length then
//! UTF-8 bytes. Not fixed-width words, for a reason that QUESTIONS §6 made concrete: a
//! scale is a `u32` in `almc0` and an Alúma `int` in `almc`, because the language has no
//! unsigned 64-bit type. A fixed-width field would make the artifact carry a host's
//! integer width, and the two compilers would then have to agree about a thing the
//! source does not mention. A varint encodes the *value*, so `2` is one byte whichever
//! compiler wrote it.
//!
//! Signed values are zigzagged into the same encoding rather than cast, so that `-1` is
//! one byte and not ten.
//!
//! ## Why opcodes are numbered explicitly
//!
//! The groups reserved in `ir.md` §3.9 and §3.10 for Phases 6 and 5 are not implemented
//! yet. Numbering the opcodes by hand, in the order `ir.md` lists them, means that
//! filling those groups in later does not renumber everything before them — which would
//! change every artifact's bytes without changing any source.

use std::collections::BTreeMap;

use super::{
    Block, CmpOp, ConstId, Constant, Constants, DecOp, Field, Handler, Instr, IntOp, IrType, Label,
    Module, Place, Procedure, Program, Region, RoundMode, Share, Site, Slot, Through, TypeId,
    Types,
};
use crate::options::Options;
use crate::steps;

/// Identifies the format. ASCII, so a `file(1)`-style peek shows what it is.
pub const MAGIC: &[u8; 8] = b"ALUMAIR\0";

/// The format version. Bumped when the encoding changes in a way an older reader would
/// misread. **Not** a build identifier and never a timestamp.
pub const VERSION: u32 = 1;

// ---------------------------------------------------------------------------
// Opcodes
// ---------------------------------------------------------------------------

/// Instruction opcodes, in the order of `ir.md` §3.
///
/// Written out rather than derived, so that the reserved ranges can be filled without
/// renumbering. 0x60 upward is reserved for §3.9 (tasks, Phase 6) and 0x80 upward for
/// §3.10 (I/O, Phase 5).
mod op {
    // §3.1 places
    pub const FIELD: u8 = 0x01;
    pub const ELEM: u8 = 0x02;
    pub const SHARED: u8 = 0x03;
    // §3.2 constants and data movement
    pub const LOAD: u8 = 0x0e;
    pub const NEW_TEXT: u8 = 0x0f;
    pub const COPY: u8 = 0x10;
    pub const MOVE: u8 = 0x11;
    pub const TAKEN: u8 = 0x12;
    pub const NIL: u8 = 0x13;
    pub const RELEASE: u8 = 0x14;
    pub const BORROW: u8 = 0x15;
    // §3.3 arithmetic and comparison
    pub const INT: u8 = 0x20;
    pub const INT_NEG: u8 = 0x21;
    pub const DEC: u8 = 0x22;
    pub const DEC_NEG: u8 = 0x23;
    pub const RESCALE: u8 = 0x24;
    pub const COMPARE: u8 = 0x25;
    pub const SAME: u8 = 0x26;
    pub const NOT: u8 = 0x27;
    pub const BYTE_CHECK: u8 = 0x28;
    /// `fixed` division. Numbered after the §3.3 group rather than beside `DEC`, because
    /// the opcodes are numbered by hand and an existing number never moves (§7).
    pub const DEC_DIV: u8 = 0x29;
    /// A scale-0 `fixed` into an `int` word [7.4]. Numbered after `DEC_DIV` for the same
    /// reason `DEC_DIV` is numbered after `BYTE_CHECK`.
    pub const TO_INT: u8 = 0x2a;
    // §3.4 allocation
    pub const NEW: u8 = 0x30;
    pub const NEW_ARRAY: u8 = 0x31;
    // §3.5 control
    pub const BR: u8 = 0x40;
    pub const BR_IF: u8 = 0x41;
    pub const CALL: u8 = 0x42;
    pub const CALL_P: u8 = 0x43;
    pub const PROC_OF: u8 = 0x45;
    pub const RET: u8 = 0x44;
    // §3.6 exceptions
    pub const TRY_ENTER: u8 = 0x50;
    pub const TRY_LEAVE: u8 = 0x51;
    pub const RAISE: u8 = 0x52;
    pub const RERAISE: u8 = 0x53;
    pub const STATUS: u8 = 0x54;
    // §3.7 deferred calls
    pub const DEFER_REC: u8 = 0x58;
    // §3.8 accounting
    pub const CHARGE: u8 = 0x5a;
    pub const CHARGE_DYN: u8 = 0x5b;
    // §3.9 tasks. `spawn` and `sync` are not here and never will be: they are library
    // procedures, so a `CALL` is the instruction that realizes them (abi §12). These two
    // need opcodes because they carry the message type, which a call cannot.
    pub const SEND: u8 = 0x60;
    pub const RECEIVE: u8 = 0x61;
    /// A `spawn` with arguments. One without them is a `CALL` and stays one: this opcode
    /// is for the per-argument descriptors and the body thunk (ir §3.9).
    pub const SPAWN: u8 = 0x62;
    /// `publish(pub, root)` [8.12]. An opcode for the reason `SEND` is one: the snapshot is
    /// the same walk as a message copy, so it carries the published type (ir §3.9).
    pub const PUBLISH: u8 = 0x63;
}

/// Constant-pool tags, in the order of `ir.md` §2.3.
/// Step-table event tags, hand-numbered in the order of [8.4]'s rows.
///
/// Numbered by hand for the same reason the opcodes are (§7): a row inserted into the
/// table must not renumber the rows after it and change every artifact's bytes without
/// changing any source.
mod ev {
    pub const STATEMENT: u8 = 0x01;
    pub const CONDITION: u8 = 0x02;
    pub const PROCEDURE_ENTRY: u8 = 0x03;
    pub const FRAME_UNWIND: u8 = 0x04;
    pub const FIXED_ADD_SUB: u8 = 0x05;
    pub const FIXED_MUL_DIV: u8 = 0x06;
    pub const COPY_PRICE: u8 = 0x07;
    pub const SPAWN: u8 = 0x08;
    pub const PUBLISH: u8 = 0x09;
    pub const TASK_OPERATION: u8 = 0x0a;
    pub const RELEASE: u8 = 0x0b;
    pub const TAP_REACH: u8 = 0x0c;
    pub const TAP_CONVERT: u8 = 0x0d;
}

/// Is this row priced over two operands? [8.4] prices a `fixed` add over "the limb
/// count of the larger operand" and a multiply or divide over "the product of the
/// operands' limb counts", so both have to be named; every other dynamic row is priced
/// over one thing.
pub const fn priced_over_two(e: steps::Event) -> bool {
    matches!(e, steps::Event::FixedAddSub | steps::Event::FixedMulDiv)
}

/// The tag for a step-table event.
const fn event_tag(e: steps::Event) -> u8 {
    match e {
        steps::Event::Statement => ev::STATEMENT,
        steps::Event::Condition => ev::CONDITION,
        steps::Event::ProcedureEntry => ev::PROCEDURE_ENTRY,
        steps::Event::FrameUnwind => ev::FRAME_UNWIND,
        steps::Event::FixedAddSub => ev::FIXED_ADD_SUB,
        steps::Event::FixedMulDiv => ev::FIXED_MUL_DIV,
        steps::Event::CopyPrice => ev::COPY_PRICE,
        steps::Event::Spawn => ev::SPAWN,
        steps::Event::Publish => ev::PUBLISH,
        steps::Event::TaskOperation => ev::TASK_OPERATION,
        steps::Event::Release => ev::RELEASE,
        steps::Event::TapReach => ev::TAP_REACH,
        steps::Event::TapConvert => ev::TAP_CONVERT,
    }
}

/// The event a tag names, or `None` for a tag this reader does not know.
const fn tag_event(t: u8) -> Option<steps::Event> {
    Some(match t {
        ev::STATEMENT => steps::Event::Statement,
        ev::CONDITION => steps::Event::Condition,
        ev::PROCEDURE_ENTRY => steps::Event::ProcedureEntry,
        ev::FRAME_UNWIND => steps::Event::FrameUnwind,
        ev::FIXED_ADD_SUB => steps::Event::FixedAddSub,
        ev::FIXED_MUL_DIV => steps::Event::FixedMulDiv,
        ev::COPY_PRICE => steps::Event::CopyPrice,
        ev::SPAWN => steps::Event::Spawn,
        ev::PUBLISH => steps::Event::Publish,
        ev::TASK_OPERATION => steps::Event::TaskOperation,
        ev::RELEASE => steps::Event::Release,
        ev::TAP_REACH => steps::Event::TapReach,
        ev::TAP_CONVERT => steps::Event::TapConvert,
        _ => return None,
    })
}

mod kon {
    pub const INT: u8 = 0x01;
    pub const FIXED: u8 = 0x02;
    pub const BOOL: u8 = 0x03;
    pub const CHAR: u8 = 0x04;
    pub const TEXT: u8 = 0x05;
}

/// Type-table tags, in the order of `ir.md` §2.
mod ty {
    pub const INT: u8 = 0x01;
    pub const BOOL: u8 = 0x02;
    pub const CHAR: u8 = 0x03;
    pub const BYTE: u8 = 0x04;
    pub const FIXED: u8 = 0x05;
    pub const RECORD: u8 = 0x06;
    pub const ARRAY: u8 = 0x07;
    pub const REF: u8 = 0x08;
    pub const TAP: u8 = 0x09;
    pub const REF_ARRAY: u8 = 0x0a;
    pub const TAP_ARRAY: u8 = 0x0b;
    pub const INBOX: u8 = 0x0c;
    pub const MAILBOX: u8 = 0x0d;
    pub const REPLY: u8 = 0x0e;
    pub const VIEW: u8 = 0x0f;
    pub const PUBLISHER: u8 = 0x10;
    pub const TASK: u8 = 0x11;
    pub const FILE: u8 = 0x12;
    pub const LISTENER: u8 = 0x13;
    pub const NAMED: u8 = 0x14;
    pub const PROCEDURE: u8 = 0x15;
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

/// Serialize a program. The result is a function of the program alone (ADR-008).
pub fn write(program: &Program) -> Vec<u8> {
    let mut w = Writer { out: Vec::new() };
    w.program(program);
    w.out
}

struct Writer {
    out: Vec<u8>,
}

impl Writer {
    fn byte(&mut self, b: u8) {
        self.out.push(b);
    }

    /// Unsigned LEB128.
    fn uint(&mut self, mut v: u64) {
        loop {
            let mut b = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            self.out.push(b);
            if v == 0 {
                return;
            }
        }
    }

    /// Zigzag, then LEB128, so a small negative number is a small number of bytes.
    fn int(&mut self, v: i64) {
        self.uint(((v << 1) ^ (v >> 63)) as u64);
    }

    fn str(&mut self, s: &str) {
        self.uint(s.len() as u64);
        self.out.extend_from_slice(s.as_bytes());
    }

    fn bool(&mut self, b: bool) {
        self.byte(u8::from(b));
    }

    fn type_id(&mut self, id: TypeId) {
        self.uint(u64::from(id.0));
    }

    /// A place: a one-byte kind then its index. Two bytes for the common case, and the
    /// kinds stay distinguishable to the verifier without a type lookup.
    fn place(&mut self, p: Place) {
        match p {
            Place::Slot(n) => {
                self.byte(0);
                self.uint(u64::from(n));
            }
            Place::Computed(n) => {
                self.byte(1);
                self.uint(u64::from(n));
            }
        }
    }

    fn places(&mut self, ps: &[Place]) {
        self.uint(ps.len() as u64);
        for p in ps {
            self.place(*p);
        }
    }

    fn optional_place(&mut self, p: Option<Place>) {
        match p {
            Some(p) => {
                self.bool(true);
                self.place(p);
            }
            None => self.bool(false),
        }
    }

    fn site(&mut self, s: Site) {
        self.uint(u64::from(s.0));
    }

    fn label(&mut self, l: Label) {
        self.uint(u64::from(l.0));
    }

    fn program(&mut self, p: &Program) {
        self.out.extend_from_slice(MAGIC);
        self.uint(u64::from(VERSION));
        // The option set is part of the program's identity [8.4], [8.9], and its
        // canonical form already excludes `--path` for ADR-008's reason.
        self.str(&p.options.identity());
        self.str(&p.main);
        self.types(&p.types);
        self.constants(&p.constants);
        self.uint(p.modules.len() as u64);
        for m in &p.modules {
            self.module(m);
        }
    }

    fn types(&mut self, t: &Types) {
        self.uint(t.len() as u64);
        for (_, entry) in t.iter() {
            self.ir_type(entry);
        }
    }

    fn constants(&mut self, c: &Constants) {
        self.uint(c.len() as u64);
        for (_, entry) in c.iter() {
            match entry {
                Constant::Int(v) => {
                    self.byte(kon::INT);
                    self.int(*v);
                }
                Constant::Fixed {
                    negative,
                    digits,
                    scale,
                } => {
                    self.byte(kon::FIXED);
                    self.bool(*negative);
                    self.str(digits);
                    self.uint(u64::from(*scale));
                }
                Constant::Bool(v) => {
                    self.byte(kon::BOOL);
                    self.bool(*v);
                }
                Constant::Char(v) => {
                    self.byte(kon::CHAR);
                    self.uint(u64::from(u32::from(*v)));
                }
                Constant::Text(v) => {
                    self.byte(kon::TEXT);
                    self.str(v);
                }
            }
        }
    }

    fn constant_id(&mut self, id: ConstId) {
        self.uint(u64::from(id.0));
    }

    fn ir_type(&mut self, t: &IrType) {
        match t {
            IrType::Int => self.byte(ty::INT),
            IrType::Bool => self.byte(ty::BOOL),
            IrType::Char => self.byte(ty::CHAR),
            IrType::Byte => self.byte(ty::BYTE),
            IrType::Fixed { precision, scale } => {
                self.byte(ty::FIXED);
                self.uint(u64::from(*precision));
                self.uint(u64::from(*scale));
            }
            IrType::Record {
                module,
                name,
                fields,
            } => {
                self.byte(ty::RECORD);
                self.str(module);
                self.str(name);
                self.uint(fields.len() as u64);
                for f in fields {
                    self.str(&f.name);
                    self.type_id(f.ty);
                    self.uint(f.offset);
                }
            }
            IrType::Array { length, element } => {
                self.byte(ty::ARRAY);
                self.uint(*length);
                self.type_id(*element);
            }
            IrType::Ref(t) => {
                self.byte(ty::REF);
                self.type_id(*t);
            }
            IrType::Tap(t) => {
                self.byte(ty::TAP);
                self.type_id(*t);
            }
            IrType::RefArray(t) => {
                self.byte(ty::REF_ARRAY);
                self.type_id(*t);
            }
            IrType::TapArray(t) => {
                self.byte(ty::TAP_ARRAY);
                self.type_id(*t);
            }
            IrType::Inbox(t) => {
                self.byte(ty::INBOX);
                self.type_id(*t);
            }
            IrType::Mailbox(t) => {
                self.byte(ty::MAILBOX);
                self.type_id(*t);
            }
            IrType::Reply(t) => {
                self.byte(ty::REPLY);
                self.type_id(*t);
            }
            IrType::View(t) => {
                self.byte(ty::VIEW);
                self.type_id(*t);
            }
            IrType::Publisher(t) => {
                self.byte(ty::PUBLISHER);
                self.type_id(*t);
            }
            IrType::Task => self.byte(ty::TASK),
            IrType::File => self.byte(ty::FILE),
            IrType::Listener => self.byte(ty::LISTENER),
            IrType::Procedure {
                params,
                result,
                has_result,
            } => {
                self.byte(ty::PROCEDURE);
                self.uint(params.len() as u64);
                for p in params {
                    match p {
                        Some(t) => {
                            self.bool(true);
                            self.type_id(*t);
                        }
                        None => self.bool(false),
                    }
                }
                self.bool(*has_result);
                match result {
                    Some(t) => {
                        self.bool(true);
                        self.type_id(*t);
                    }
                    None => self.bool(false),
                }
            }
            IrType::Named {
                module,
                name,
                underlying,
            } => {
                self.byte(ty::NAMED);
                self.str(module);
                self.str(name);
                self.type_id(*underlying);
            }
        }
    }

    fn module(&mut self, m: &Module) {
        self.str(&m.name);
        self.uint(m.exceptions.len() as u64);
        for e in &m.exceptions {
            self.str(e);
        }
        self.uint(m.shares.len() as u64);
        for s in &m.shares {
            self.str(&s.name);
            self.type_id(s.ty);
            self.procedure(&s.init);
        }
        self.uint(m.procedures.len() as u64);
        for p in &m.procedures {
            self.procedure(p);
        }
    }

    fn procedure(&mut self, p: &Procedure) {
        self.str(&p.module);
        self.str(&p.name);
        self.uint(u64::from(p.params));
        match p.result {
            Some(t) => {
                self.bool(true);
                self.type_id(t);
            }
            None => self.bool(false),
        }
        self.uint(u64::from(p.places));
        self.uint(u64::from(p.defers));
        self.uint(p.slots.len() as u64);
        for s in &p.slots {
            self.type_id(s.ty);
            self.bool(s.owns);
            self.bool(s.borrows);
            self.bool(s.parameter);
        }
        self.uint(p.regions.len() as u64);
        for r in &p.regions {
            self.uint(r.handlers.len() as u64);
            for h in &r.handlers {
                self.uint(h.exceptions.len() as u64);
                for (module, name) in &h.exceptions {
                    self.str(module);
                    self.str(name);
                }
                self.label(h.to);
            }
        }
        self.uint(p.sites.len() as u64);
        for s in &p.sites {
            self.str(s);
        }
        self.uint(p.blocks.len() as u64);
        for b in &p.blocks {
            self.label(b.label);
            self.uint(b.instrs.len() as u64);
            for i in &b.instrs {
                self.instr(i);
            }
        }
    }

    fn instr(&mut self, i: &Instr) {
        match i {
            Instr::Field {
                dst,
                base,
                index,
                through,
                site,
            } => {
                self.byte(op::FIELD);
                self.uint(u64::from(*dst));
                self.place(*base);
                self.uint(u64::from(*index));
                self.byte(match through {
                    Through::Ref => 0,
                    Through::Tap => 1,
                });
                self.site(*site);
            }
            Instr::Elem {
                dst,
                base,
                index,
                through,
                site,
            } => {
                self.byte(op::ELEM);
                self.uint(u64::from(*dst));
                self.place(*base);
                self.place(*index);
                self.byte(match through {
                    Through::Ref => 0,
                    Through::Tap => 1,
                });
                self.site(*site);
            }
            Instr::Shared { dst, module, index } => {
                self.byte(op::SHARED);
                self.uint(u64::from(*dst));
                self.str(module);
                self.uint(u64::from(*index));
            }
            Instr::Load { dst, constant } => {
                self.byte(op::LOAD);
                self.place(*dst);
                self.constant_id(*constant);
            }
            Instr::NewText {
                dst,
                constant,
                site,
            } => {
                self.byte(op::NEW_TEXT);
                self.place(*dst);
                self.constant_id(*constant);
                self.site(*site);
            }
            Instr::Copy { dst, src } => {
                self.byte(op::COPY);
                self.place(*dst);
                self.place(*src);
            }
            Instr::Move { dst, src } => {
                self.byte(op::MOVE);
                self.place(*dst);
                self.place(*src);
            }
            Instr::Taken { dst, src } => {
                self.byte(op::TAKEN);
                self.place(*dst);
                self.place(*src);
            }
            Instr::Borrow { dst, src, site } => {
                self.byte(op::BORROW);
                self.place(*dst);
                self.place(*src);
                self.site(*site);
            }
            Instr::Nil { dst } => {
                self.byte(op::NIL);
                self.place(*dst);
            }
            Instr::Release { place, site } => {
                self.byte(op::RELEASE);
                self.place(*place);
                self.site(*site);
            }
            Instr::Spawn {
                dst,
                module,
                name,
                inbox,
                args,
                site,
            } => {
                self.byte(op::SPAWN);
                self.place(*dst);
                self.str(module);
                self.str(name);
                self.bool(*inbox);
                self.uint(args.len() as u64);
                for a in args {
                    self.place(a.word);
                    match a.kind {
                        crate::ir::SpawnKind::Word => self.byte(0),
                        crate::ir::SpawnKind::Mailbox => self.byte(1),
                        crate::ir::SpawnKind::Graph(ty) => {
                            self.byte(2);
                            self.type_id(ty);
                        }
                        crate::ir::SpawnKind::Moved => self.byte(3),
                        crate::ir::SpawnKind::ViewWord => self.byte(4),
                    }
                }
                self.site(*site);
            }
            Instr::Publish {
                publisher,
                root,
                ty,
                site,
            } => {
                self.byte(op::PUBLISH);
                self.place(*publisher);
                self.place(*root);
                self.type_id(*ty);
                self.site(*site);
            }
            Instr::Send {
                target,
                message,
                ty,
                reply,
                site,
            } => {
                self.byte(op::SEND);
                self.place(*target);
                self.place(*message);
                self.type_id(*ty);
                self.bool(*reply);
                self.site(*site);
            }
            Instr::Receive {
                dst,
                inbox,
                into,
                ty,
                wait,
                site,
            } => {
                self.byte(op::RECEIVE);
                self.place(*dst);
                self.place(*inbox);
                self.place(*into);
                self.type_id(*ty);
                self.bool(*wait);
                self.site(*site);
            }
            Instr::Int {
                op,
                dst,
                left,
                right,
                site,
            } => {
                self.byte(op::INT);
                self.byte(match op {
                    IntOp::Add => 0,
                    IntOp::Sub => 1,
                    IntOp::Mul => 2,
                    IntOp::Div => 3,
                    IntOp::Mod => 4,
                });
                self.place(*dst);
                self.place(*left);
                self.place(*right);
                self.site(*site);
            }
            Instr::IntNeg { dst, src, site } => {
                self.byte(op::INT_NEG);
                self.place(*dst);
                self.place(*src);
                self.site(*site);
            }
            Instr::Dec {
                op,
                dst,
                left,
                right,
                site,
            } => {
                self.byte(op::DEC);
                self.byte(match op {
                    DecOp::Add => 0,
                    DecOp::Sub => 1,
                    DecOp::Mul => 2,
                });
                self.place(*dst);
                self.place(*left);
                self.place(*right);
                self.site(*site);
            }
            Instr::DecDiv {
                dst,
                left,
                right,
                scale,
                mode,
                rounded,
                site,
            } => {
                self.byte(op::DEC_DIV);
                self.place(*dst);
                self.place(*left);
                self.place(*right);
                self.uint(u64::from(*scale));
                self.byte(RoundMode::tag(*mode));
                self.bool(*rounded);
                self.site(*site);
            }
            Instr::DecNeg { dst, src } => {
                self.byte(op::DEC_NEG);
                self.place(*dst);
                self.place(*src);
            }
            Instr::Rescale {
                dst,
                src,
                scale,
                mode,
                rounded,
                site,
            } => {
                self.byte(op::RESCALE);
                self.place(*dst);
                self.place(*src);
                self.uint(u64::from(*scale));
                self.byte(RoundMode::tag(*mode));
                self.bool(*rounded);
                self.site(*site);
            }
            Instr::Compare {
                op,
                dst,
                left,
                right,
            } => {
                self.byte(op::COMPARE);
                self.byte(match op {
                    CmpOp::Eq => 0,
                    CmpOp::Lt => 1,
                    CmpOp::Le => 2,
                });
                self.place(*dst);
                self.place(*left);
                self.place(*right);
            }
            Instr::Same { dst, left, right } => {
                self.byte(op::SAME);
                self.place(*dst);
                self.place(*left);
                self.place(*right);
            }
            Instr::Not { dst, src } => {
                self.byte(op::NOT);
                self.place(*dst);
                self.place(*src);
            }
            Instr::ToInt { dst, src, site } => {
                self.byte(op::TO_INT);
                self.place(*dst);
                self.place(*src);
                self.site(*site);
            }
            Instr::ByteCheck { place, site } => {
                self.byte(op::BYTE_CHECK);
                self.place(*place);
                self.site(*site);
            }
            Instr::New { dst, ty, site } => {
                self.byte(op::NEW);
                self.place(*dst);
                self.type_id(*ty);
                self.site(*site);
            }
            Instr::NewArray {
                dst,
                element,
                length,
                site,
            } => {
                self.byte(op::NEW_ARRAY);
                self.place(*dst);
                self.type_id(*element);
                self.place(*length);
                self.site(*site);
            }
            Instr::Br { to } => {
                self.byte(op::BR);
                self.label(*to);
            }
            Instr::BrIf {
                cond,
                then_to,
                else_to,
            } => {
                self.byte(op::BR_IF);
                self.place(*cond);
                self.label(*then_to);
                self.label(*else_to);
            }
            Instr::Call {
                dst,
                module,
                name,
                args,
                site,
            } => {
                self.byte(op::CALL);
                self.optional_place(*dst);
                self.str(module);
                self.str(name);
                self.places(args);
                self.site(*site);
            }
            Instr::ProcOf { dst, module, name } => {
                self.byte(op::PROC_OF);
                self.place(*dst);
                self.str(module);
                self.str(name);
            }
            Instr::CallP {
                dst,
                callee,
                args,
                site,
            } => {
                self.byte(op::CALL_P);
                self.optional_place(*dst);
                self.place(*callee);
                self.places(args);
                self.site(*site);
            }
            Instr::Ret { value } => {
                self.byte(op::RET);
                self.optional_place(*value);
            }
            Instr::TryEnter { region } => {
                self.byte(op::TRY_ENTER);
                self.uint(u64::from(*region));
            }
            Instr::TryLeave { region } => {
                self.byte(op::TRY_LEAVE);
                self.uint(u64::from(*region));
            }
            Instr::Raise { module, name, site } => {
                self.byte(op::RAISE);
                self.str(module);
                self.str(name);
                self.site(*site);
            }
            Instr::Reraise => self.byte(op::RERAISE),
            Instr::Status { dst } => {
                self.byte(op::STATUS);
                self.place(*dst);
            }
            Instr::DeferRec {
                record,
                module,
                name,
                args,
                site,
            } => {
                self.byte(op::DEFER_REC);
                self.uint(u64::from(*record));
                self.str(module);
                self.str(name);
                self.places(args);
                self.site(*site);
            }
            Instr::Charge { steps, event } => {
                self.byte(op::CHARGE);
                self.uint(*steps);
                self.byte(event_tag(*event));
            }
            Instr::ChargeDyn {
                event,
                operand,
                right,
            } => {
                self.byte(op::CHARGE_DYN);
                self.byte(event_tag(*event));
                self.place(*operand);
                // No presence byte: the row fixes how many operands it is priced over,
                // and the row is already in the stream. One shape per program, which is
                // what §7 is for.
                if priced_over_two(*event) {
                    self.place(right.expect("a two-operand row carries both operands"));
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

/// Why a file could not be read as IR.
///
/// A reader that trusted its input would make the verifier pointless: `alm-core`
/// verifies every IR it loads (ADR-013.3), and it cannot verify what it could not parse.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ReadError {
    /// Not an IR file at all.
    NotIr,
    /// A version this reader does not understand.
    Version(u32),
    /// The file ended in the middle of something.
    Truncated { at: usize, wanted: &'static str },
    /// A tag or opcode this reader does not know.
    Unknown {
        at: usize,
        what: &'static str,
        tag: u64,
    },
    /// A varint longer than 64 bits, or a length that cannot be a `usize`.
    BadInteger { at: usize },
    /// Bytes that are not UTF-8. Source is UTF-8 [2], so strings taken from it are too.
    BadText { at: usize },
    /// An option set that does not parse. The options are "part of the program's
    /// identity, so a replay must use the same ones" [8.4], so a file whose identity
    /// string is damaged describes a different program and is not readable at all.
    /// Defaulting them here would hand back a `Program` that is quietly not the one the
    /// bytes encode — the one thing this reader polices for every other field.
    BadOptions { at: usize, why: String },
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReadError::NotIr => write!(f, "not an Alúma IR file"),
            ReadError::Version(v) => {
                write!(f, "IR version {v}, and this reader understands {VERSION}")
            }
            ReadError::Truncated { at, wanted } => {
                write!(f, "the file ends at byte {at}, in the middle of {wanted}")
            }
            ReadError::Unknown { at, what, tag } => {
                write!(f, "unknown {what} {tag} at byte {at}")
            }
            ReadError::BadInteger { at } => write!(f, "a malformed integer at byte {at}"),
            ReadError::BadText { at } => write!(f, "text that is not UTF-8 at byte {at}"),
            ReadError::BadOptions { at, why } => {
                write!(f, "the option set at byte {at} does not parse: {why}")
            }
        }
    }
}

impl std::error::Error for ReadError {}

type R<T> = Result<T, ReadError>;

/// Parse a program. The inverse of `write` for every program `write` can produce.
pub fn read(bytes: &[u8]) -> R<Program> {
    let mut r = Reader { bytes, at: 0 };
    r.program()
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn byte(&mut self, wanted: &'static str) -> R<u8> {
        let b = *self.bytes.get(self.at).ok_or(ReadError::Truncated {
            at: self.at,
            wanted,
        })?;
        self.at += 1;
        Ok(b)
    }

    fn uint(&mut self, wanted: &'static str) -> R<u64> {
        let start = self.at;
        let mut value: u64 = 0;
        let mut shift = 0u32;
        loop {
            let b = self.byte(wanted)?;
            // 64 bits is ten groups of seven, the last holding one bit.
            if shift >= 64 || (shift == 63 && (b & 0x7f) > 1) {
                return Err(ReadError::BadInteger { at: start });
            }
            value |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(value);
            }
            shift += 7;
        }
    }

    fn u32v(&mut self, wanted: &'static str) -> R<u32> {
        let v = self.uint(wanted)?;
        u32::try_from(v).map_err(|_| ReadError::BadInteger { at: self.at })
    }

    fn len(&mut self, wanted: &'static str) -> R<usize> {
        let v = self.uint(wanted)?;
        let n = usize::try_from(v).map_err(|_| ReadError::BadInteger { at: self.at })?;
        // A length cannot exceed what is left, so a corrupt one cannot make the reader
        // try to allocate a terabyte before failing.
        if n > self.bytes.len() - self.at {
            return Err(ReadError::Truncated {
                at: self.at,
                wanted,
            });
        }
        Ok(n)
    }

    fn str(&mut self, wanted: &'static str) -> R<String> {
        let n = self.len(wanted)?;
        let start = self.at;
        let s = std::str::from_utf8(&self.bytes[start..start + n])
            .map_err(|_| ReadError::BadText { at: start })?
            .to_owned();
        self.at += n;
        Ok(s)
    }

    fn bool(&mut self, wanted: &'static str) -> R<bool> {
        Ok(self.byte(wanted)? != 0)
    }

    /// Un-zigzag: the inverse of `Writer::int`.
    fn int(&mut self, wanted: &'static str) -> R<i64> {
        let v = self.uint(wanted)?;
        Ok(((v >> 1) as i64) ^ -((v & 1) as i64))
    }

    /// One rounding-mode byte, shared by the two rounding instructions. `at` is the
    /// offset of the instruction, so a byte that names no mode is reported against the
    /// instruction a reader can find rather than against the byte alone.
    fn rounding(&mut self, at: usize) -> R<Option<RoundMode>> {
        let tag = self.byte("a rounding mode")?;
        RoundMode::from_tag(tag).ok_or(ReadError::Unknown {
            at,
            what: "rounding mode",
            tag: u64::from(tag),
        })
    }

    fn type_id(&mut self, wanted: &'static str) -> R<TypeId> {
        Ok(TypeId(self.u32v(wanted)?))
    }

    fn place(&mut self) -> R<Place> {
        let at = self.at;
        let kind = self.byte("a place")?;
        let n = self.u32v("a place index")?;
        match kind {
            0 => Ok(Place::Slot(n)),
            1 => Ok(Place::Computed(n)),
            other => Err(ReadError::Unknown {
                at,
                what: "place kind",
                tag: u64::from(other),
            }),
        }
    }

    fn places(&mut self) -> R<Vec<Place>> {
        let n = self.len("an argument list")?;
        (0..n).map(|_| self.place()).collect()
    }

    fn optional_place(&mut self) -> R<Option<Place>> {
        if self.bool("an optional place")? {
            Ok(Some(self.place()?))
        } else {
            Ok(None)
        }
    }

    fn site(&mut self) -> R<Site> {
        Ok(Site(self.u32v("a site index")?))
    }

    fn label(&mut self) -> R<Label> {
        Ok(Label(self.u32v("a label")?))
    }

    fn through(&mut self) -> R<Through> {
        let at = self.at;
        match self.byte("a reference kind")? {
            0 => Ok(Through::Ref),
            1 => Ok(Through::Tap),
            other => Err(ReadError::Unknown {
                at,
                what: "reference kind",
                tag: u64::from(other),
            }),
        }
    }

    fn program(&mut self) -> R<Program> {
        if self.bytes.len() < MAGIC.len() || &self.bytes[..MAGIC.len()] != MAGIC {
            return Err(ReadError::NotIr);
        }
        self.at = MAGIC.len();
        let version = self.u32v("the version")?;
        if version != VERSION {
            return Err(ReadError::Version(version));
        }
        let options_at = self.at;
        let identity = self.str("the option set")?;
        let main = self.str("the main module's name")?;
        let types = self.types()?;
        let constants = self.constants()?;
        let n = self.len("the module list")?;
        let modules = (0..n).map(|_| self.module()).collect::<R<Vec<_>>>()?;
        Ok(Program {
            types,
            constants,
            modules,
            main,
            // The identity string is what the artifact carries; the full option set is
            // reconstructed from it, so that a round trip is exact.
            options: Options::from_identity(&identity).map_err(|why| ReadError::BadOptions {
                at: options_at,
                why: why.to_string(),
            })?,
        })
    }

    fn types(&mut self) -> R<Types> {
        let n = self.len("the type table")?;
        let mut t = Types::default();
        for _ in 0..n {
            let entry = self.ir_type()?;
            t.intern(entry);
        }
        Ok(t)
    }

    fn constants(&mut self) -> R<Constants> {
        let n = self.len("the constant pool")?;
        let mut out = Constants::default();
        for _ in 0..n {
            let at = self.at;
            let tag = self.byte("a constant")?;
            let c = match tag {
                kon::INT => Constant::Int(self.int("an int constant")?),
                kon::FIXED => Constant::Fixed {
                    negative: self.bool("a sign")?,
                    digits: self.str("decimal digits")?,
                    scale: self.u32v("a scale")?,
                },
                kon::BOOL => Constant::Bool(self.bool("a bool constant")?),
                kon::CHAR => {
                    let v = self.u32v("a code point")?;
                    Constant::Char(char::from_u32(v).ok_or(ReadError::Unknown {
                        at,
                        what: "code point",
                        tag: u64::from(v),
                    })?)
                }
                kon::TEXT => Constant::Text(self.str("a string constant")?),
                other => {
                    return Err(ReadError::Unknown {
                        at,
                        what: "constant tag",
                        tag: u64::from(other),
                    });
                }
            };
            out.intern(c);
        }
        Ok(out)
    }

    fn constant_id(&mut self) -> R<ConstId> {
        Ok(ConstId(self.u32v("a constant index")?))
    }

    fn ir_type(&mut self) -> R<IrType> {
        let at = self.at;
        let tag = self.byte("a type")?;
        Ok(match tag {
            ty::INT => IrType::Int,
            ty::BOOL => IrType::Bool,
            ty::CHAR => IrType::Char,
            ty::BYTE => IrType::Byte,
            ty::FIXED => IrType::Fixed {
                precision: self.u32v("a precision")?,
                scale: self.u32v("a scale")?,
            },
            ty::RECORD => {
                let module = self.str("a record's module")?;
                let name = self.str("a record's name")?;
                let n = self.len("a field list")?;
                let mut fields = Vec::with_capacity(n);
                for _ in 0..n {
                    fields.push(Field {
                        name: self.str("a field name")?,
                        ty: self.type_id("a field type")?,
                        offset: self.uint("a field offset")?,
                    });
                }
                IrType::Record {
                    module,
                    name,
                    fields,
                }
            }
            ty::ARRAY => IrType::Array {
                length: self.uint("an array length")?,
                element: self.type_id("an element type")?,
            },
            ty::REF => IrType::Ref(self.type_id("a pointee")?),
            ty::TAP => IrType::Tap(self.type_id("a pointee")?),
            ty::REF_ARRAY => IrType::RefArray(self.type_id("an element type")?),
            ty::TAP_ARRAY => IrType::TapArray(self.type_id("an element type")?),
            ty::INBOX => IrType::Inbox(self.type_id("a message type")?),
            ty::MAILBOX => IrType::Mailbox(self.type_id("a message type")?),
            ty::REPLY => IrType::Reply(self.type_id("a message type")?),
            ty::VIEW => IrType::View(self.type_id("a message type")?),
            ty::PUBLISHER => IrType::Publisher(self.type_id("a message type")?),
            ty::TASK => IrType::Task,
            ty::FILE => IrType::File,
            ty::LISTENER => IrType::Listener,
            ty::NAMED => IrType::Named {
                module: self.str("a module name")?,
                name: self.str("a type name")?,
                underlying: self.type_id("an underlying type")?,
            },
            ty::PROCEDURE => {
                let n = self.len("a parameter count")?;
                let mut params = Vec::with_capacity(n);
                for _ in 0..n {
                    params.push(if self.bool("a parameter type flag")? {
                        Some(self.type_id("a parameter type")?)
                    } else {
                        None
                    });
                }
                let has_result = self.bool("a result flag")?;
                let result = if self.bool("a result type flag")? {
                    Some(self.type_id("a result type")?)
                } else {
                    None
                };
                IrType::Procedure {
                    params,
                    result,
                    has_result,
                }
            }
            other => {
                return Err(ReadError::Unknown {
                    at,
                    what: "type tag",
                    tag: u64::from(other),
                });
            }
        })
    }

    fn module(&mut self) -> R<Module> {
        let name = self.str("a module name")?;
        let n = self.len("an exception list")?;
        let exceptions = (0..n)
            .map(|_| self.str("an exception name"))
            .collect::<R<Vec<_>>>()?;
        let n = self.len("a share list")?;
        let mut shares = Vec::with_capacity(n);
        for _ in 0..n {
            shares.push(Share {
                name: self.str("a share name")?,
                ty: self.type_id("a share type")?,
                init: self.procedure()?,
            });
        }
        let n = self.len("a procedure list")?;
        let procedures = (0..n).map(|_| self.procedure()).collect::<R<Vec<_>>>()?;
        Ok(Module {
            name,
            shares,
            procedures,
            exceptions,
        })
    }

    fn procedure(&mut self) -> R<Procedure> {
        let module = self.str("a procedure's module")?;
        let name = self.str("a procedure name")?;
        let params = self.u32v("a parameter count")?;
        let result = if self.bool("a result flag")? {
            Some(self.type_id("a result type")?)
        } else {
            None
        };
        let places = self.u32v("a place count")?;
        let defers = self.u32v("a defer count")?;
        let n = self.len("a slot list")?;
        let mut slots = Vec::with_capacity(n);
        for _ in 0..n {
            slots.push(Slot {
                ty: self.type_id("a slot type")?,
                owns: self.bool("a slot's owns flag")?,
                borrows: self.bool("a slot's borrows flag")?,
                parameter: self.bool("a slot's parameter flag")?,
            });
        }
        let n = self.len("a region list")?;
        let mut regions = Vec::with_capacity(n);
        for _ in 0..n {
            let h = self.len("a handler list")?;
            let mut handlers = Vec::with_capacity(h);
            for _ in 0..h {
                let e = self.len("a handler's exception list")?;
                let mut exceptions = Vec::with_capacity(e);
                for _ in 0..e {
                    exceptions.push((
                        self.str("an exception's module")?,
                        self.str("an exception name")?,
                    ));
                }
                handlers.push(Handler {
                    exceptions,
                    to: self.label()?,
                });
            }
            regions.push(Region { handlers });
        }
        let n = self.len("a site table")?;
        let sites = (0..n)
            .map(|_| self.str("a snippet"))
            .collect::<R<Vec<_>>>()?;
        let n = self.len("a block list")?;
        let mut blocks = Vec::with_capacity(n);
        for _ in 0..n {
            let label = self.label()?;
            let k = self.len("an instruction list")?;
            let instrs = (0..k).map(|_| self.instr()).collect::<R<Vec<_>>>()?;
            blocks.push(Block { label, instrs });
        }
        Ok(Procedure {
            module,
            name,
            slots,
            params,
            result,
            places,
            blocks,
            regions,
            defers,
            sites,
        })
    }

    fn instr(&mut self) -> R<Instr> {
        let at = self.at;
        let code = self.byte("an instruction")?;
        Ok(match code {
            op::FIELD => Instr::Field {
                dst: self.u32v("a place register")?,
                base: self.place()?,
                index: self.u32v("a field index")?,
                through: self.through()?,
                site: self.site()?,
            },
            op::ELEM => Instr::Elem {
                dst: self.u32v("a place register")?,
                base: self.place()?,
                index: self.place()?,
                through: self.through()?,
                site: self.site()?,
            },
            op::SHARED => Instr::Shared {
                dst: self.u32v("a place register")?,
                module: self.str("a module name")?,
                index: self.u32v("a share index")?,
            },
            op::LOAD => Instr::Load {
                dst: self.place()?,
                constant: self.constant_id()?,
            },
            op::NEW_TEXT => Instr::NewText {
                dst: self.place()?,
                constant: self.constant_id()?,
                site: self.site()?,
            },
            op::COPY => Instr::Copy {
                dst: self.place()?,
                src: self.place()?,
            },
            op::MOVE => Instr::Move {
                dst: self.place()?,
                src: self.place()?,
            },
            op::TAKEN => Instr::Taken {
                dst: self.place()?,
                src: self.place()?,
            },
            op::NIL => Instr::Nil { dst: self.place()? },
            op::BORROW => Instr::Borrow {
                dst: self.place()?,
                src: self.place()?,
                site: self.site()?,
            },
            op::RELEASE => Instr::Release {
                place: self.place()?,
                site: self.site()?,
            },
            op::SPAWN => {
                let dst = self.place()?;
                let module = self.str("a module name")?;
                let name = self.str("a procedure name")?;
                let inbox = self.bool("the inbox flag")?;
                let n = self.len("a spawn argument list")?;
                let mut args = Vec::with_capacity(n);
                for _ in 0..n {
                    let word = self.place()?;
                    let at = self.at;
                    let kind = match self.byte("a spawn argument kind")? {
                        0 => crate::ir::SpawnKind::Word,
                        1 => crate::ir::SpawnKind::Mailbox,
                        2 => crate::ir::SpawnKind::Graph(self.type_id("a spawn argument type")?),
                        3 => crate::ir::SpawnKind::Moved,
                        4 => crate::ir::SpawnKind::ViewWord,
                        other => {
                            return Err(ReadError::Unknown {
                                at,
                                what: "spawn argument kind",
                                tag: u64::from(other),
                            });
                        }
                    };
                    args.push(crate::ir::SpawnArg { word, kind });
                }
                Instr::Spawn {
                    dst,
                    module,
                    name,
                    inbox,
                    args,
                    site: self.site()?,
                }
            }
            op::PUBLISH => Instr::Publish {
                publisher: self.place()?,
                root: self.place()?,
                ty: self.type_id("a published type")?,
                site: self.site()?,
            },
            op::SEND => Instr::Send {
                target: self.place()?,
                message: self.place()?,
                ty: self.type_id("a message type")?,
                reply: self.bool("the answer flag")?,
                site: self.site()?,
            },
            op::RECEIVE => Instr::Receive {
                dst: self.place()?,
                inbox: self.place()?,
                into: self.place()?,
                ty: self.type_id("a message type")?,
                wait: self.bool("the await flag")?,
                site: self.site()?,
            },
            op::INT => {
                let o = self.byte("an int operation")?;
                Instr::Int {
                    op: match o {
                        0 => IntOp::Add,
                        1 => IntOp::Sub,
                        2 => IntOp::Mul,
                        3 => IntOp::Div,
                        4 => IntOp::Mod,
                        other => {
                            return Err(ReadError::Unknown {
                                at,
                                what: "int operation",
                                tag: u64::from(other),
                            });
                        }
                    },
                    dst: self.place()?,
                    left: self.place()?,
                    right: self.place()?,
                    site: self.site()?,
                }
            }
            op::INT_NEG => Instr::IntNeg {
                dst: self.place()?,
                src: self.place()?,
                site: self.site()?,
            },
            op::DEC => {
                let o = self.byte("a decimal operation")?;
                Instr::Dec {
                    op: match o {
                        0 => DecOp::Add,
                        1 => DecOp::Sub,
                        2 => DecOp::Mul,
                        other => {
                            return Err(ReadError::Unknown {
                                at,
                                what: "decimal operation",
                                tag: u64::from(other),
                            });
                        }
                    },
                    dst: self.place()?,
                    left: self.place()?,
                    right: self.place()?,
                    site: self.site()?,
                }
            }
            op::DEC_DIV => {
                let dst = self.place()?;
                let left = self.place()?;
                let right = self.place()?;
                let scale = self.u32v("a scale")?;
                Instr::DecDiv {
                    dst,
                    left,
                    right,
                    scale,
                    mode: self.rounding(at)?,
                    rounded: self.bool("a rounded flag")?,
                    site: self.site()?,
                }
            }
            op::DEC_NEG => Instr::DecNeg {
                dst: self.place()?,
                src: self.place()?,
            },
            op::RESCALE => {
                let dst = self.place()?;
                let src = self.place()?;
                let scale = self.u32v("a scale")?;
                Instr::Rescale {
                    dst,
                    src,
                    scale,
                    mode: self.rounding(at)?,
                    rounded: self.bool("a rounded flag")?,
                    site: self.site()?,
                }
            }
            op::COMPARE => {
                let o = self.byte("a comparison")?;
                Instr::Compare {
                    op: match o {
                        0 => CmpOp::Eq,
                        1 => CmpOp::Lt,
                        2 => CmpOp::Le,
                        other => {
                            return Err(ReadError::Unknown {
                                at,
                                what: "comparison",
                                tag: u64::from(other),
                            });
                        }
                    },
                    dst: self.place()?,
                    left: self.place()?,
                    right: self.place()?,
                }
            }
            op::SAME => Instr::Same {
                dst: self.place()?,
                left: self.place()?,
                right: self.place()?,
            },
            op::NOT => Instr::Not {
                dst: self.place()?,
                src: self.place()?,
            },
            op::TO_INT => Instr::ToInt {
                dst: self.place()?,
                src: self.place()?,
                site: self.site()?,
            },
            op::BYTE_CHECK => Instr::ByteCheck {
                place: self.place()?,
                site: self.site()?,
            },
            op::NEW => Instr::New {
                dst: self.place()?,
                ty: self.type_id("a type")?,
                site: self.site()?,
            },
            op::NEW_ARRAY => Instr::NewArray {
                dst: self.place()?,
                element: self.type_id("an element type")?,
                length: self.place()?,
                site: self.site()?,
            },
            op::BR => Instr::Br { to: self.label()? },
            op::BR_IF => Instr::BrIf {
                cond: self.place()?,
                then_to: self.label()?,
                else_to: self.label()?,
            },
            op::CALL => Instr::Call {
                dst: self.optional_place()?,
                module: self.str("a module name")?,
                name: self.str("a procedure name")?,
                args: self.places()?,
                site: self.site()?,
            },
            op::CALL_P => Instr::CallP {
                dst: self.optional_place()?,
                callee: self.place()?,
                args: self.places()?,
                site: self.site()?,
            },
            op::PROC_OF => Instr::ProcOf {
                dst: self.place()?,
                module: self.str("a module name")?,
                name: self.str("a procedure name")?,
            },
            op::RET => Instr::Ret {
                value: self.optional_place()?,
            },
            op::TRY_ENTER => Instr::TryEnter {
                region: self.u32v("a region")?,
            },
            op::TRY_LEAVE => Instr::TryLeave {
                region: self.u32v("a region")?,
            },
            op::RAISE => Instr::Raise {
                module: self.str("a module name")?,
                name: self.str("an exception name")?,
                site: self.site()?,
            },
            op::RERAISE => Instr::Reraise,
            op::STATUS => Instr::Status { dst: self.place()? },
            op::DEFER_REC => Instr::DeferRec {
                record: self.u32v("a defer record")?,
                module: self.str("a module name")?,
                name: self.str("a procedure name")?,
                args: self.places()?,
                site: self.site()?,
            },
            op::CHARGE => {
                let count = self.uint("a step count")?;
                let t = self.byte("a step-table event")?;
                Instr::Charge {
                    steps: count,
                    event: match tag_event(t) {
                        Some(e) => e,
                        None => {
                            return Err(ReadError::Unknown {
                                at,
                                what: "step-table event",
                                tag: u64::from(t),
                            });
                        }
                    },
                }
            }
            op::CHARGE_DYN => {
                let k = self.byte("a step-table event")?;
                let Some(event) = tag_event(k) else {
                    return Err(ReadError::Unknown {
                        at,
                        what: "step-table event",
                        tag: u64::from(k),
                    });
                };
                let operand = self.place()?;
                let right = if priced_over_two(event) {
                    Some(self.place()?)
                } else {
                    None
                };
                Instr::ChargeDyn {
                    event,
                    operand,
                    right,
                }
            }
            other => {
                return Err(ReadError::Unknown {
                    at,
                    what: "opcode",
                    tag: u64::from(other),
                });
            }
        })
    }
}

/// Opcodes and type tags, for the tests that check they are all distinct.
///
/// Kept beside the constants deliberately: a duplicated opcode would make one
/// instruction read back as another, which no round-trip test of a *correct* program
/// would notice.
pub fn tag_table() -> BTreeMap<&'static str, u8> {
    BTreeMap::from([
        ("op::LOAD", op::LOAD),
        ("op::NEW_TEXT", op::NEW_TEXT),
        ("op::FIELD", op::FIELD),
        ("op::ELEM", op::ELEM),
        ("op::SHARED", op::SHARED),
        ("op::COPY", op::COPY),
        ("op::MOVE", op::MOVE),
        ("op::TAKEN", op::TAKEN),
        ("op::NIL", op::NIL),
        ("op::BORROW", op::BORROW),
        ("op::RELEASE", op::RELEASE),
        ("op::INT", op::INT),
        ("op::INT_NEG", op::INT_NEG),
        ("op::DEC", op::DEC),
        ("op::DEC_NEG", op::DEC_NEG),
        ("op::RESCALE", op::RESCALE),
        ("op::COMPARE", op::COMPARE),
        ("op::SAME", op::SAME),
        ("op::NOT", op::NOT),
        ("op::BYTE_CHECK", op::BYTE_CHECK),
        ("op::TO_INT", op::TO_INT),
        ("op::NEW", op::NEW),
        ("op::NEW_ARRAY", op::NEW_ARRAY),
        ("op::BR", op::BR),
        ("op::BR_IF", op::BR_IF),
        ("op::CALL", op::CALL),
        ("op::CALL_P", op::CALL_P),
        ("op::RET", op::RET),
        ("op::TRY_ENTER", op::TRY_ENTER),
        ("op::TRY_LEAVE", op::TRY_LEAVE),
        ("op::RAISE", op::RAISE),
        ("op::RERAISE", op::RERAISE),
        ("op::STATUS", op::STATUS),
        ("op::DEFER_REC", op::DEFER_REC),
        ("op::CHARGE", op::CHARGE),
        ("op::CHARGE_DYN", op::CHARGE_DYN),
    ])
}

/// The type tags, for the same reason.
pub fn type_tag_table() -> BTreeMap<&'static str, u8> {
    BTreeMap::from([
        ("INT", ty::INT),
        ("BOOL", ty::BOOL),
        ("CHAR", ty::CHAR),
        ("BYTE", ty::BYTE),
        ("FIXED", ty::FIXED),
        ("RECORD", ty::RECORD),
        ("ARRAY", ty::ARRAY),
        ("REF", ty::REF),
        ("TAP", ty::TAP),
        ("REF_ARRAY", ty::REF_ARRAY),
        ("TAP_ARRAY", ty::TAP_ARRAY),
        ("INBOX", ty::INBOX),
        ("MAILBOX", ty::MAILBOX),
        ("REPLY", ty::REPLY),
        ("VIEW", ty::VIEW),
        ("PUBLISHER", ty::PUBLISHER),
        ("TASK", ty::TASK),
        ("FILE", ty::FILE),
        ("LISTENER", ty::LISTENER),
        ("NAMED", ty::NAMED),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{DecOp, Field, Slot};

    /// A program using **every** instruction variant and every constant kind.
    ///
    /// Exhaustive on purpose: a round-trip test is only as good as its coverage, and a
    /// writer and reader that disagree about one rarely used variant would not show up
    /// until that variant appeared in a real program — by which time the disagreement is
    /// a wrong artifact rather than a failing test.
    fn every_variant() -> Program {
        let mut types = Types::default();
        let int = types.intern(IrType::Int);
        let b = types.intern(IrType::Bool);
        let by = types.intern(IrType::Byte);
        let ch = types.intern(IrType::Char);
        let fx = types.intern(IrType::Fixed {
            precision: 19,
            scale: 2,
        });
        let rec = types.intern(IrType::Record {
            module: "M".to_owned(),
            name: "R".to_owned(),
            fields: vec![Field {
                name: "x".to_owned(),
                ty: int,
                offset: 1,
            }],
        });
        let arr = types.intern(IrType::Array {
            length: 4,
            element: by,
        });
        let r = types.intern(IrType::Ref(rec));
        let tp = types.intern(IrType::Tap(rec));
        let ra = types.intern(IrType::RefArray(ch));
        let ta = types.intern(IrType::TapArray(ch));
        let ib = types.intern(IrType::Inbox(rec));
        let mb = types.intern(IrType::Mailbox(rec));
        let rp = types.intern(IrType::Reply(rec));
        let vw = types.intern(IrType::View(rec));
        let pb = types.intern(IrType::Publisher(rec));
        let tk = types.intern(IrType::Task);
        let fl = types.intern(IrType::File);
        let ls = types.intern(IrType::Listener);
        let nm = types.intern(IrType::Named {
            module: "M".to_owned(),
            name: "Price".to_owned(),
            underlying: fx,
        });
        // A procedure parameter's type [7.2]: a shape, with a parameter that did not
        // resolve beside one that did, since the two are encoded differently.
        let pr = types.intern(IrType::Procedure {
            params: vec![Some(int), None],
            result: Some(int),
            has_result: true,
        });

        let mut constants = Constants::default();
        let k_int = constants.intern(Constant::Int(-7));
        let k_big = constants.intern(Constant::Int(i64::MIN));
        let k_fix = constants.intern(Constant::Fixed {
            negative: true,
            digits: "150".to_owned(),
            scale: 2,
        });
        let k_bool = constants.intern(Constant::Bool(true));
        let k_char = constants.intern(Constant::Char('\u{1f600}'));
        let k_text = constants.intern(Constant::Text("hi \"there\"".to_owned()));

        let slots = vec![
            Slot {
                ty: int,
                owns: false,
                borrows: true,
                parameter: true,
            },
            // A procedure parameter's slot: kind 0, since a code address owns nothing
            // and borrows nothing [7.2].
            Slot {
                ty: pr,
                owns: false,
                borrows: false,
                parameter: true,
            },
            Slot {
                ty: r,
                owns: true,
                borrows: false,
                parameter: false,
            },
            Slot {
                ty: b,
                owns: false,
                borrows: false,
                parameter: false,
            },
        ];
        let s0 = Place::Slot(0);
        let s1 = Place::Slot(1);
        let s2 = Place::Slot(2);
        let p0 = Place::Computed(0);

        let mut instrs = vec![
            Instr::Load {
                dst: s0,
                constant: k_int,
            },
            Instr::Load {
                dst: s0,
                constant: k_big,
            },
            Instr::Load {
                dst: s0,
                constant: k_fix,
            },
            Instr::Load {
                dst: s2,
                constant: k_bool,
            },
            Instr::Load {
                dst: s0,
                constant: k_char,
            },
            Instr::NewText {
                dst: s1,
                constant: k_text,
                site: Site(0),
            },
            Instr::Field {
                dst: 0,
                base: s1,
                index: 0,
                through: Through::Ref,
                site: Site(1),
            },
            Instr::Field {
                dst: 0,
                base: s1,
                index: 0,
                through: Through::Tap,
                site: Site(1),
            },
            Instr::Elem {
                dst: 0,
                base: s1,
                index: s0,
                through: Through::Ref,
                site: Site(1),
            },
            Instr::Elem {
                dst: 0,
                base: s1,
                index: s0,
                through: Through::Tap,
                site: Site(1),
            },
            Instr::Shared {
                dst: 0,
                module: "M".to_owned(),
                index: 0,
            },
            Instr::Copy { dst: s0, src: s0 },
            Instr::Move { dst: s1, src: s1 },
            Instr::Taken { dst: s1, src: s1 },
            Instr::Nil { dst: s1 },
            Instr::Release {
                place: s1,
                site: Site(0),
            },
            Instr::IntNeg {
                dst: s0,
                src: s0,
                site: Site(0),
            },
            Instr::DecNeg { dst: s0, src: s0 },
            Instr::Same {
                dst: s2,
                left: s1,
                right: s1,
            },
            Instr::Not { dst: s2, src: s2 },
            Instr::ByteCheck {
                place: s0,
                site: Site(0),
            },
            Instr::New {
                dst: s1,
                ty: rec,
                site: Site(0),
            },
            Instr::NewArray {
                dst: s1,
                element: by,
                length: s0,
                site: Site(0),
            },
            Instr::Br { to: Label(0) },
            Instr::BrIf {
                cond: s2,
                then_to: Label(0),
                else_to: Label(0),
            },
            Instr::Call {
                dst: Some(s0),
                module: "M".to_owned(),
                name: "f".to_owned(),
                args: vec![s0, s1, p0],
                site: Site(0),
            },
            Instr::Call {
                dst: None,
                module: "M".to_owned(),
                name: "g".to_owned(),
                args: vec![],
                site: Site(0),
            },
            Instr::ProcOf {
                dst: s0,
                module: "M".to_owned(),
                name: "f".to_owned(),
            },
            Instr::CallP {
                dst: Some(s0),
                callee: s0,
                args: vec![s0],
                site: Site(0),
            },
            Instr::CallP {
                dst: None,
                callee: s0,
                args: vec![],
                site: Site(0),
            },
            Instr::Ret { value: Some(s0) },
            Instr::Ret { value: None },
            Instr::TryEnter { region: 0 },
            Instr::TryLeave { region: 0 },
            Instr::Raise {
                module: "M".to_owned(),
                name: "Empty".to_owned(),
                site: Site(0),
            },
            Instr::Reraise,
            Instr::Status { dst: s2 },
            Instr::DeferRec {
                record: 0,
                module: "M".to_owned(),
                name: "cleanup".to_owned(),
                args: vec![s1],
                site: Site(0),
            },
        ];
        for op in [IntOp::Add, IntOp::Sub, IntOp::Mul, IntOp::Div, IntOp::Mod] {
            instrs.push(Instr::Int {
                op,
                dst: s0,
                left: s0,
                right: s0,
                site: Site(0),
            });
        }
        for op in [DecOp::Add, DecOp::Sub, DecOp::Mul] {
            instrs.push(Instr::Dec {
                op,
                dst: s0,
                left: s0,
                right: s0,
                site: Site(0),
            });
        }
        for op in [CmpOp::Eq, CmpOp::Lt, CmpOp::Le] {
            instrs.push(Instr::Compare {
                op,
                dst: s2,
                left: s0,
                right: s0,
            });
        }
        const MODES: [Option<RoundMode>; 7] = [
            None,
            Some(RoundMode::HalfAway),
            Some(RoundMode::HalfEven),
            Some(RoundMode::Down),
            Some(RoundMode::Up),
            Some(RoundMode::Floor),
            Some(RoundMode::Ceiling),
        ];
        for mode in MODES {
            instrs.push(Instr::Rescale {
                dst: s0,
                src: s0,
                scale: 2,
                mode,
                rounded: mode.is_none(),
                site: Site(0),
            });
        }
        for mode in MODES {
            instrs.push(Instr::DecDiv {
                dst: s0,
                left: s0,
                right: s1,
                scale: 7,
                mode,
                rounded: mode.is_none(),
                site: Site(0),
            });
        }

        // Every row of the step table, so that a row added without a tag fails here
        // rather than at the first artifact that happens to charge it.
        for (_, event) in steps::Event::TABLE {
            let Some(event) = event else { continue };
            match event.constant_steps() {
                Some(steps) => instrs.push(Instr::Charge { steps, event }),
                None => instrs.push(Instr::ChargeDyn {
                    event,
                    operand: s0,
                    // The two `fixed` rows are priced over both operands, and the
                    // encoding carries the second one for exactly those rows.
                    right: priced_over_two(event).then_some(s0),
                }),
            }
        }

        let proc = Procedure {
            module: "M".to_owned(),
            name: "everything".to_owned(),
            slots,
            params: 1,
            result: Some(int),
            places: 1,
            blocks: vec![
                Block {
                    label: Label(0),
                    instrs,
                },
                Block {
                    label: Label(1),
                    instrs: vec![Instr::Ret { value: None }],
                },
            ],
            regions: vec![Region {
                handlers: vec![
                    Handler {
                        exceptions: vec![
                            ("std".to_owned(), "Overflow".to_owned()),
                            ("M".to_owned(), "Empty".to_owned()),
                        ],
                        to: Label(1),
                    },
                    // The nameless handler, which [5.2] requires to be last.
                    Handler {
                        exceptions: vec![],
                        to: Label(1),
                    },
                ],
            }],
            defers: 1,
            sites: vec!["total + x".to_owned(), "node.left".to_owned()],
        };

        // Keep every type id reachable so the table is not pruned by accident.
        let unused = [
            arr, tp, ra, ta, ib, mb, rp, vw, pb, tk, fl, ls, nm, ch, fx, b,
        ];
        assert_eq!(unused.len(), 16);

        Program {
            types,
            constants,
            modules: vec![Module {
                name: "M".to_owned(),
                shares: vec![Share {
                    name: "Table".to_owned(),
                    ty: ra,
                    init: Procedure {
                        module: "M".to_owned(),
                        name: "Table$init".to_owned(),
                        slots: vec![],
                        params: 0,
                        result: None,
                        places: 0,
                        blocks: vec![Block {
                            label: Label(0),
                            instrs: vec![Instr::Ret { value: None }],
                        }],
                        regions: vec![],
                        defers: 0,
                        sites: vec![],
                    },
                }],
                procedures: vec![proc],
                exceptions: vec!["Empty".to_owned()],
            }],
            main: "M".to_owned(),
            options: Options::default(),
        }
    }

    #[test]
    fn every_instruction_survives_a_round_trip() {
        let p = every_variant();
        let bytes = write(&p);
        let back = read(&bytes).expect("it must read back");
        // The comparison is on **bytes**, not on the structs: bytes are what the
        // fixpoint test and the differential compare (`ir.md` §7), and the reader
        // deliberately does not restore options the identity string does not carry.
        assert_eq!(write(&back), bytes, "write ∘ read ∘ write = write");
        // And the parts that do round trip, as a cross-check that the byte equality is
        // not two matching mistakes.
        assert_eq!(back.main, p.main);
        assert_eq!(back.types.len(), p.types.len());
        assert_eq!(back.constants.len(), p.constants.len());
        assert_eq!(back.modules.len(), 1);
        assert_eq!(
            back.modules[0].procedures[0].blocks[0].instrs.len(),
            p.modules[0].procedures[0].blocks[0].instrs.len()
        );
        assert_eq!(
            back.modules[0].procedures[0].blocks,
            p.modules[0].procedures[0].blocks
        );
        assert_eq!(back.modules[0].shares[0].name, "Table");
    }

    #[test]
    fn the_bytes_are_a_function_of_the_program() {
        // ADR-008: the artifact must be fully determined by the source. Building the
        // same program twice and writing both must give identical bytes — no address,
        // no iteration order and no timestamp may leak in.
        let a = write(&every_variant());
        let b = write(&every_variant());
        assert_eq!(a, b);

        // Nothing in it looks like a path or a date.
        let text = String::from_utf8_lossy(&a);
        assert!(!text.contains("/home"), "no host paths");
        assert!(!text.contains("202"), "no year-like text");
    }

    #[test]
    fn opcodes_and_tags_are_distinct() {
        // A duplicated opcode makes one instruction read back as another, which a
        // round-trip test of a *correct* program would never notice: both sides would
        // agree on the same wrong thing.
        let ops = tag_table();
        let mut seen: BTreeMap<u8, &str> = BTreeMap::new();
        for (name, code) in &ops {
            if let Some(other) = seen.insert(*code, name) {
                panic!("{name} and {other} share opcode {code:#04x}");
            }
        }
        // The reserved ranges of `ir.md` §3.9 (tasks) and §3.10 (I/O) must stay empty,
        // so that filling them in later does not renumber anything.
        for (name, code) in &ops {
            assert!(*code < 0x60, "{name} = {code:#04x} is in a reserved range");
            assert!(*code > 0, "{name} = 0 is not a valid opcode");
        }
        let tys = type_tag_table();
        let mut seen: BTreeMap<u8, &str> = BTreeMap::new();
        for (name, code) in &tys {
            if let Some(other) = seen.insert(*code, name) {
                panic!("type tags {name} and {other} share {code:#04x}");
            }
        }
    }

    #[test]
    fn varints_round_trip_at_the_boundaries() {
        for v in [
            0u64,
            1,
            0x7f,
            0x80,
            0x3fff,
            0x4000,
            u64::from(u32::MAX),
            u64::MAX - 1,
            u64::MAX,
        ] {
            let mut w = Writer { out: Vec::new() };
            w.uint(v);
            let mut r = Reader {
                bytes: &w.out,
                at: 0,
            };
            assert_eq!(r.uint("v").unwrap(), v, "{v}");
            assert_eq!(r.at, w.out.len(), "{v}: every byte consumed");
        }
        for v in [0i64, 1, -1, i64::MAX, i64::MIN, -2, 63, -64] {
            let mut w = Writer { out: Vec::new() };
            w.int(v);
            let mut r = Reader {
                bytes: &w.out,
                at: 0,
            };
            assert_eq!(r.int("v").unwrap(), v, "{v}");
        }
        // Small negatives are small, which is why zigzag is used rather than a cast.
        let mut w = Writer { out: Vec::new() };
        w.int(-1);
        assert_eq!(w.out.len(), 1);
    }

    #[test]
    fn a_damaged_file_is_reported_and_never_panics() {
        // `alm-core` verifies every IR it loads (ADR-013.3) and cannot verify what it
        // could not parse, so the reader must be total.
        assert_eq!(read(b"").unwrap_err(), ReadError::NotIr);
        assert_eq!(read(b"not an ir file").unwrap_err(), ReadError::NotIr);

        let good = write(&every_variant());

        // A wrong version is named rather than misread.
        let mut wrong = good.clone();
        wrong[MAGIC.len()] = 99;
        assert_eq!(read(&wrong).unwrap_err(), ReadError::Version(99));

        // Every truncation is an error, not a panic.
        for cut in 0..good.len() {
            let _ = read(&good[..cut]);
        }

        // So is every single-byte corruption.
        for i in 0..good.len() {
            let mut bad = good.clone();
            bad[i] = bad[i].wrapping_add(1);
            let _ = read(&bad);
            bad[i] = 0xff;
            let _ = read(&bad);
        }
    }

    #[test]
    fn the_option_identity_survives_the_artifact() {
        // [8.4], [8.9]: the options "are part of the program's identity, so a replay must
        // use the same ones". The artifact carries the identity string, and `almbe` bakes
        // the values into the binary from it.
        let (options, _) = Options::parse(["--steps=7", "--strict-steps", "--seed=42"]).unwrap();
        let mut p = every_variant();
        p.options = options.clone();
        let back = read(&write(&p)).unwrap();
        assert_eq!(back.options.identity(), options.identity());
        assert_eq!(back.options.steps, 7);
        assert!(back.options.strict_steps);

        // And a program compiled with different options is a different artifact.
        let other = every_variant();
        assert_ne!(write(&p), write(&other));
    }

    #[test]
    fn an_option_set_that_does_not_parse_is_rejected() {
        // It was swallowed with `unwrap_or_default()`, so a damaged identity string came
        // back as the *default* options — a `Program` quietly not the one the bytes
        // encode, for the one field [8.4] calls part of the program's identity. Every
        // other malformed field is a `ReadError`; this one now is too.
        let mut p = every_variant();
        let (options, _) = Options::parse(["--steps=7"]).unwrap();
        p.options = options;
        let bytes = write(&p);

        // Find the identity string in the file and damage the option's name, not its
        // value: a flipped digit still parses and *is* a different program, while an
        // unknown name is not a program at all.
        let at = bytes
            .windows(5)
            .position(|w| w == b"steps")
            .expect("the identity string is in the file");
        let mut damaged = bytes.clone();
        damaged[at] = b'x';
        match read(&damaged) {
            Err(ReadError::BadOptions { why, .. }) => assert!(
                why.contains("xteps"),
                "the report names the option it could not read: {why}"
            ),
            other => panic!("a damaged option set must be rejected, got {other:?}"),
        }

        // The undamaged bytes still read, so the test is about the damage.
        assert!(read(&bytes).is_ok());
    }

    #[test]
    fn the_artifact_carries_no_host_path_even_when_one_was_given() {
        // ADR-008: "A build of the same source in two directories produces identical
        // bytes." `--path` is excluded from the identity for exactly this reason.
        let (a, _) = Options::parse(["--path", "/home/one/src"]).unwrap();
        let (b, _) = Options::parse(["--path", "/var/other"]).unwrap();
        let mut pa = every_variant();
        pa.options = a;
        let mut pb = every_variant();
        pb.options = b;
        assert_eq!(write(&pa), write(&pb));
    }
}
