//! Which types a message, a published graph or a shared value may hold.
//!
//! Three rules, one walk. [8.2] says what a message may carry, [8.12] what may be
//! published, and [4.2] that a shared value must satisfy both. Each is a statement about
//! the *reachable* types — "directly or through references" [8.2] — so the walk follows
//! fields, elements and references, and stops on a cycle, which recursive record types
//! make ordinary [4.3].
//!
//! `tap` is in every list: it names a slot in one task's heap [7.6], so it is meaningless
//! anywhere the value may be copied to another task or built before round 1.

use std::collections::BTreeSet;

use crate::types::{TypeId, TypeKind, Types};

/// What the value is for, which decides which kinds are refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Use {
    /// A message type [8.2]: `reply` and `view` are allowed, the rest are not.
    Message,
    /// A published graph [8.12]: no addresses at all.
    Published,
    /// A shared value [4.2]: both of the above at once.
    Shared,
}

impl Use {
    /// How the rule is named in a diagnostic, and the section it comes from.
    fn describe(self) -> (&'static str, &'static str) {
        match self {
            Use::Message => ("a message", "8.2"),
            Use::Published => ("a published value", "8.12"),
            Use::Shared => ("a shared value", "4.2"),
        }
    }

    /// Is this kind refused here? `reply` and `view` are the only difference between
    /// the three rules: a message may carry them, the other two may not.
    fn refuses(self, kind: &TypeKind) -> bool {
        match kind {
            TypeKind::Inbox(_)
            | TypeKind::Mailbox(_)
            | TypeKind::Publisher(_)
            | TypeKind::Task(_)
            | TypeKind::Tap(_)
            | TypeKind::TapArray(_) => true,
            TypeKind::Reply(_) | TypeKind::View(_) => self != Use::Message,
            // `File` and `Listener` are the predefined opaque reference types [9.3, 9.7].
            TypeKind::Opaque { .. } => true,
            _ => false,
        }
    }
}

/// The first refused type reachable from `id`, named as it is written, or `None` when
/// the type is allowed.
///
/// Only the first: a record with four mailboxes in it is one mistake, not four, and the
/// name of one of them is enough to find it.
pub fn offender(types: &Types, id: TypeId, what: Use) -> Option<String> {
    let mut seen = BTreeSet::new();
    walk(types, id, what, &mut seen)
}

fn walk(types: &Types, id: TypeId, what: Use, seen: &mut BTreeSet<TypeId>) -> Option<String> {
    let under = types.underlying(id);
    if !seen.insert(under) {
        return None;
    }
    let kind = types.kind(under);
    if what.refuses(kind) {
        return Some(types.describe(id));
    }
    match kind {
        TypeKind::Record { fields, .. } => {
            for f in fields {
                if let Some(bad) = walk(types, f.ty, what, seen) {
                    return Some(bad);
                }
            }
            None
        }
        TypeKind::Array { element, .. } | TypeKind::Ref(element) | TypeKind::RefArray(element) => {
            walk(types, *element, what, seen)
        }
        _ => None,
    }
}

/// The message a diagnostic carries when `offender` found something.
pub fn why(what: Use, offender: &str) -> String {
    let (name, section) = what.describe();
    format!(
        "{name} cannot contain {offender} [{section}]: a message is copied to another \
         task, a published value is read by other tasks, and a shared value is built \
         before round 1, so nothing that names a place in one task's heap belongs in any \
         of them"
    )
}
