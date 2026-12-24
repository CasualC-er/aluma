//! Where a failure goes: the open-region stack of each block, and each region's
//! enclosing region (`ir.md` §3.6, §8.5, `abi.md` §6.2).
//!
//! Shared by the verifier and the backend on purpose. §8.5 *proves* the stack is the
//! same on every path to a block, and §3.6 lets the backend rely on that to emit no
//! run-time push and no per-site handler search. Two computations of the same property
//! — one that checks it and one that depends on it — is one more than can be kept in
//! step, and the way they would come apart is a failure dispatching to the wrong
//! handler, which no test of either half alone would catch.

use super::{Instr, Label, Procedure};
use std::collections::{BTreeMap, BTreeSet};

/// The static region structure of one procedure.
#[derive(Debug, Default)]
pub struct Regions {
    /// Block label → the regions open at its first instruction, innermost last.
    pub at: BTreeMap<u32, Vec<u32>>,
    /// Region → the region enclosing it, or `None` for an outermost one. Absent for a
    /// region no path enters, whose handlers are unreachable.
    pub enclosing: BTreeMap<u32, Option<u32>>,
    /// Blocks reached with two different stacks, and malformed `tryleave`s: §8.5's
    /// faults, phrased for the verifier to report. The backend requires this empty,
    /// which `verify` guarantees before anything is emitted.
    pub faults: Vec<String>,
}

impl Regions {
    /// The regions open at a block, innermost last.
    pub fn open_at(&self, label: Label) -> &[u32] {
        self.at.get(&label.0).map_or(&[], Vec::as_slice)
    }

    /// The innermost region open at a block, if any — the dispatch a failure there
    /// belongs to (`abi.md` §6.2).
    pub fn innermost_at(&self, label: Label) -> Option<u32> {
        self.open_at(label).last().copied()
    }
}

/// Walk the procedure's ordinary edges and record both.
pub fn of(p: &Procedure) -> Regions {
    let mut out = Regions::default();
    if p.blocks.is_empty() {
        return out;
    }
    let index: BTreeMap<u32, usize> = p
        .blocks
        .iter()
        .enumerate()
        .map(|(i, b)| (b.label.0, i))
        .collect();

    // A first walk, for the stack at each `tryenter`. That is a region's enclosing
    // stack, and a handler runs with its own region already left, so a handler block is
    // entered with the stack of *its* region's `tryenter`.
    //
    // Handler blocks are seeds, not just the entry block. A `try` whose body always
    // raises has no ordinary edge out of the body at all, so its continuation -- and
    // every `try` after it -- is reachable only *through* the handler. Seeding only the
    // entry block left those regions out of `enclosing` entirely, and the backend then
    // emitted a dispatch block for the first region and branches to dispatch blocks for
    // the rest, which `llvm-as` rejects as a use of an undefined label. Five sequential
    // `try` statements whose bodies each end in `raise` is the smallest shape that shows
    // it, and nothing in the corpus had that shape before.
    //
    // Seeding is circular -- a handler's stack is the very thing being computed -- so
    // this is a fixpoint: walk, seed the handlers of every region whose stack is now
    // known, walk again, until no region is added. Each round can only add regions, and
    // there are finitely many, so it terminates.
    let mut enclosing_stack: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    loop {
        let before = enclosing_stack.len();
        let mut seeds: Vec<(usize, Vec<u32>)> = vec![(0usize, Vec::new())];
        for (ri, r) in p.regions.iter().enumerate() {
            let Some(outer) = enclosing_stack.get(&(ri as u32)) else {
                continue; // its stack is not known yet; a later round may reach it
            };
            for h in &r.handlers {
                if let Some(&bi) = index.get(&h.to.0) {
                    seeds.push((bi, outer.clone()));
                }
            }
        }
        let mut seen: BTreeSet<usize> = BTreeSet::new();
        let mut work = seeds;
        while let Some((bi, stack)) = work.pop() {
            if !seen.insert(bi) {
                continue;
            }
            let Some(block) = p.blocks.get(bi) else {
                continue;
            };
            let mut stack: Vec<u32> = stack;
            for instr in &block.instrs {
                match instr {
                    Instr::TryEnter { region } => {
                        enclosing_stack
                            .entry(*region)
                            .or_insert_with(|| stack.clone());
                        stack.push(*region);
                    }
                    Instr::TryLeave { .. } => {
                        stack.pop();
                    }
                    _ => {}
                }
                for to in targets(instr) {
                    if let Some(&next) = index.get(&to.0) {
                        work.push((next, stack.clone()));
                    }
                }
            }
        }
        if enclosing_stack.len() == before {
            break;
        }
    }

    for (region, stack) in &enclosing_stack {
        out.enclosing.insert(*region, stack.last().copied());
    }

    // The real walk, seeded from the entry block and from every handler, each with the
    // stack of its own region's `tryenter` — the handler runs *outside* its region.
    let mut starts: Vec<(usize, Vec<u32>)> = vec![(0, Vec::new())];
    for (ri, r) in p.regions.iter().enumerate() {
        let Some(outer) = enclosing_stack.get(&(ri as u32)) else {
            continue; // never entered, so its handlers are unreachable
        };
        for h in &r.handlers {
            if let Some(&bi) = index.get(&h.to.0) {
                starts.push((bi, outer.clone()));
            }
        }
    }
    let mut known: BTreeMap<usize, Vec<u32>> = BTreeMap::new();
    let mut work = starts;
    while let Some((bi, stack)) = work.pop() {
        match known.get(&bi) {
            Some(open) if *open == stack => continue,
            Some(open) => {
                out.faults.push(format!(
                    "block {bi} is reached with the open regions {open:?} on one path and {stack:?} on another"
                ));
                continue;
            }
            None => {
                known.insert(bi, stack.clone());
            }
        }
        let mut stack = stack;
        for (ii, instr) in p.blocks[bi].instrs.iter().enumerate() {
            match instr {
                Instr::TryEnter { region } => stack.push(*region),
                Instr::TryLeave { region } => match stack.pop() {
                    Some(open) if open == *region => {}
                    Some(open) => out.faults.push(format!(
                        "block {bi}, instruction {ii} leaves region {region} while region {open} is the innermost open one"
                    )),
                    None => out.faults.push(format!(
                        "block {bi}, instruction {ii} leaves region {region} with no region open"
                    )),
                },
                _ => {}
            }
            for to in targets(instr) {
                if let Some(&next) = index.get(&to.0) {
                    work.push((next, stack.clone()));
                }
            }
            if matches!(instr, Instr::Ret { .. }) && !stack.is_empty() {
                out.faults.push(format!(
                    "block {bi}, instruction {ii} returns with regions {stack:?} still open"
                ));
            }
        }
    }
    for (bi, stack) in known {
        out.at.insert(p.blocks[bi].label.0, stack);
    }
    out
}

/// The ordinary control-flow targets of an instruction. **Not the failure edge**, which
/// §3.6 deliberately keeps out of the block graph.
pub fn targets(i: &Instr) -> Vec<Label> {
    match i {
        Instr::Br { to } => vec![*to],
        Instr::BrIf {
            then_to, else_to, ..
        } => vec![*then_to, *else_to],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Block, Handler, Label, Procedure, Region};

    /// Two `try` regions, the second nested in the first — the shape `almc0` lowers a
    /// nested `try` into, with the outer `tryleave` in the join block that both the
    /// normal path and the inner handler reach, each with the outer region still open.
    fn nested() -> Procedure {
        let block = |label: u32, instrs| Block {
            label: Label(label),
            instrs,
        };
        Procedure {
            module: "M".to_owned(),
            name: "p".to_owned(),
            slots: Vec::new(),
            params: 0,
            result: None,
            places: 0,
            blocks: vec![
                block(
                    0,
                    vec![
                        Instr::TryEnter { region: 0 },
                        Instr::TryEnter { region: 1 },
                        Instr::TryLeave { region: 1 },
                        Instr::Br { to: Label(3) },
                    ],
                ),
                // The inner handler, which runs with the outer region still open.
                block(4, vec![Instr::Br { to: Label(3) }]),
                // The join, where the outer region is left on the normal path.
                block(
                    3,
                    vec![Instr::TryLeave { region: 0 }, Instr::Br { to: Label(1) }],
                ),
                // The outer handler, which runs with nothing open.
                block(2, vec![Instr::Br { to: Label(1) }]),
                block(1, vec![Instr::Ret { value: None }]),
            ],
            regions: vec![
                Region {
                    handlers: vec![Handler {
                        exceptions: Vec::new(),
                        to: Label(2),
                    }],
                },
                Region {
                    handlers: vec![Handler {
                        exceptions: vec![("M".to_owned(), "Full".to_owned())],
                        to: Label(4),
                    }],
                },
            ],
            defers: 0,
            sites: Vec::new(),
        }
    }

    #[test]
    fn a_handler_runs_outside_its_own_region_and_inside_the_enclosing_one() {
        let r = of(&nested());
        assert!(r.faults.is_empty(), "{:?}", r.faults);
        // Region 1's handler is reached with region 0 still open: the exception left
        // region 1 to get there, and nothing left region 0.
        assert_eq!(r.open_at(Label(4)), [0]);
        // Region 0's handler runs with nothing open.
        assert_eq!(r.open_at(Label(2)), []);
        assert_eq!(r.innermost_at(Label(4)), Some(0));
        assert_eq!(r.innermost_at(Label(2)), None);
    }

    #[test]
    fn a_regions_enclosing_region_is_static() {
        let r = of(&nested());
        assert_eq!(r.enclosing.get(&0), Some(&None));
        assert_eq!(r.enclosing.get(&1), Some(&Some(0)));
    }

    /// A block's entry stack is *not* the stack at every instruction in it: here every
    /// region is opened and closed inside block 0, so the entry stack is empty while
    /// three of its instructions are inside a region. A backend that read only this
    /// would send every failure out of the frame — which is exactly what happened.
    #[test]
    fn the_entry_stack_of_a_block_is_the_stack_before_its_first_instruction() {
        let r = of(&nested());
        assert_eq!(r.open_at(Label(0)), []);
    }

    #[test]
    fn a_block_reached_with_two_different_stacks_is_a_fault() {
        let mut p = nested();
        // Make block 0 fall into block 1 while region 0 is still open, so block 1 is
        // reached both with it open and, from the handler, without it.
        p.blocks[0].instrs = vec![Instr::TryEnter { region: 0 }, Instr::Br { to: Label(1) }];
        let r = of(&p);
        assert!(
            r.faults.iter().any(|f| f.contains("on one path")),
            "{:?}",
            r.faults
        );
    }

    /// A `try` whose body always raises leaves no ordinary edge out of the body, so
    /// everything after it is reachable only *through* the handler.
    ///
    /// Seeding the walk from the entry block alone left every later region out of
    /// `enclosing`, and the backend emits one dispatch block per region in that map
    /// (abi §6.2) while every failure site inside a region branches to its dispatch by
    /// name: the result was a branch to a label that was never emitted, which `llvm-as`
    /// rejects. This is why the walk is a fixpoint -- a handler's own stack is the thing
    /// being computed, so the regions it reaches can only be found in a later round.
    #[test]
    fn a_region_reachable_only_through_a_handler_is_still_found() {
        let block = |label: u32, instrs| Block {
            label: Label(label),
            instrs,
        };
        let raise = || Instr::Raise {
            module: "M".to_owned(),
            name: "Boom".to_owned(),
            site: super::super::Site(0),
        };
        let p = Procedure {
            module: "M".to_owned(),
            name: "p".to_owned(),
            slots: Vec::new(),
            params: 0,
            result: None,
            places: 0,
            blocks: vec![
                // The first `try`: its body raises, so block 0 has no ordinary successor
                // and nothing reaches the `tryleave` at block 9.
                block(0, vec![Instr::TryEnter { region: 0 }, raise()]),
                block(
                    9,
                    vec![Instr::TryLeave { region: 0 }, Instr::Br { to: Label(1) }],
                ),
                // Its handler, the only path to the second `try`.
                block(2, vec![Instr::Br { to: Label(1) }]),
                block(1, vec![Instr::TryEnter { region: 1 }, raise()]),
                block(
                    8,
                    vec![Instr::TryLeave { region: 1 }, Instr::Br { to: Label(3) }],
                ),
                block(4, vec![Instr::Br { to: Label(3) }]),
                block(3, vec![Instr::Ret { value: None }]),
            ],
            regions: vec![
                Region {
                    handlers: vec![Handler {
                        exceptions: Vec::new(),
                        to: Label(2),
                    }],
                },
                Region {
                    handlers: vec![Handler {
                        exceptions: Vec::new(),
                        to: Label(4),
                    }],
                },
            ],
            defers: 0,
            sites: Vec::new(),
        };
        let r = of(&p);
        assert!(r.faults.is_empty(), "{:?}", r.faults);
        // Both regions are entered, and neither encloses the other: the second `try`
        // begins after the first has been left, even though the only way there is
        // through the first's handler.
        assert_eq!(r.enclosing.get(&0), Some(&None));
        assert_eq!(r.enclosing.get(&1), Some(&None));
        assert_eq!(r.open_at(Label(1)), []);
        assert_eq!(r.open_at(Label(4)), []);
    }

    #[test]
    fn a_region_no_path_enters_has_no_enclosing_region_recorded() {
        let mut p = nested();
        p.blocks[0].instrs = vec![Instr::Br { to: Label(1) }];
        let r = of(&p);
        assert!(r.enclosing.is_empty(), "{:?}", r.enclosing);
    }
}
