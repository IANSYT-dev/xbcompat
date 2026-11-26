//! An exhaustive check of the marking protocol under x86's memory model.
//!
//! x86 is TSO: each thread's stores go through a FIFO store buffer, its
//! loads see its own buffered stores first, and a locked instruction (the
//! submission's `swap`) drains the buffer and is atomic. That is all the
//! reordering a writer and a submission can see of each other, so a model of
//! just that, with every interleaving enumerated, says whether the order of
//! marks can lose a write. What it leaves out: page protection and faults
//! (the guards' own ordering, `Watch::on_fault`), and the copy being more
//! than one load (the title promises not to write submitted bytes while a
//! submission runs, so the copy only races with writes to other bytes).
//!
//! Threads:
//! - two barrier writers: store data, mark the line, mark the summary;
//! - a guard-path writer: store data, mark the whole page;
//! - a submitter, twice: swap the page mark, swap the summary, swap the
//!   line if the summary was set, copy if anything was taken.
//!
//! The property: when every thread is done and every buffer drained, one
//! more submission makes the copy equal the data. Two broken orders are
//! checked too, to show the model finds what it is for.

use std::collections::HashSet;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Loc {
    Data,
    Line,
    Summary,
    Whole,
}

const LOCS: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Variant {
    /// What the barrier and `take_page` do.
    Correct,
    /// The barrier marks the summary before the line.
    SummaryFirst,
    /// The submission copies, then clears the line with a plain store.
    ClearAfterCopy,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct State {
    mem: [u8; LOCS],
    copy: u8,
    /// Store buffers of the three writers (the submitter stores only with
    /// swaps, which do not buffer, except in ClearAfterCopy: index 3).
    buffers: [Vec<(Loc, u8)>; 4],
    pcs: [usize; 4],
    /// Submitter registers: page mark, summary, line taken.
    regs: [u8; 3],
    submits: u8,
}

fn writer_program(variant: Variant, k: usize) -> Vec<(Loc, u8)> {
    match k {
        // Barrier writers: data, then the line and the summary.
        0 | 1 => {
            let value = k as u8 + 1;
            if variant == Variant::SummaryFirst {
                vec![(Loc::Data, value), (Loc::Summary, 1), (Loc::Line, 1)]
            } else {
                vec![(Loc::Data, value), (Loc::Line, 1), (Loc::Summary, 1)]
            }
        }
        // The guard path: data, then the whole page.
        _ => vec![(Loc::Data, 3), (Loc::Whole, 1)],
    }
}

fn read(state: &State, thread: usize, loc: Loc) -> u8 {
    state.buffers[thread].iter().rev().find(|(l, _)| *l == loc).map_or(state.mem[loc as usize], |&(_, v)| v)
}

/// One submission, run alone at quiescence (what the next frame does).
fn final_submit(state: &mut State) {
    let whole = std::mem::replace(&mut state.mem[Loc::Whole as usize], 0);
    let summary = std::mem::replace(&mut state.mem[Loc::Summary as usize], 0);
    let line = if summary != 0 { std::mem::replace(&mut state.mem[Loc::Line as usize], 0) } else { 0 };
    if whole != 0 || line != 0 {
        state.copy = state.mem[Loc::Data as usize];
    }
}

const SUBMITTER: usize = 3;
const SUBMITS: u8 = 2;

/// The submitter's next step, if it can take one now (a swap needs its
/// buffer drained).
fn submitter_step(variant: Variant, state: &State) -> Option<State> {
    if state.submits == SUBMITS {
        return None;
    }
    let mut s = state.clone();
    let drained = s.buffers[SUBMITTER].is_empty();
    let swap = |s: &mut State, loc: Loc| std::mem::replace(&mut s.mem[loc as usize], 0);
    match s.pcs[SUBMITTER] {
        0 if drained => s.regs[0] = swap(&mut s, Loc::Whole),
        1 if drained => s.regs[1] = swap(&mut s, Loc::Summary),
        2 => {
            if variant == Variant::ClearAfterCopy {
                // Copy first, then clear the line after.
                s.regs[2] = read(&s, SUBMITTER, Loc::Line);
            } else if s.regs[1] != 0 {
                if !drained {
                    return None;
                }
                s.regs[2] = swap(&mut s, Loc::Line);
            } else {
                s.regs[2] = 0;
            }
        }
        3 => {
            let take = if variant == Variant::ClearAfterCopy { s.regs[1] != 0 } else { s.regs[0] != 0 || s.regs[2] != 0 };
            if take || s.regs[0] != 0 {
                s.copy = read(&s, SUBMITTER, Loc::Data);
            }
            if variant == Variant::ClearAfterCopy && s.regs[1] != 0 {
                s.buffers[SUBMITTER].push((Loc::Line, 0));
            }
        }
        _ => return None,
    }
    s.pcs[SUBMITTER] += 1;
    if s.pcs[SUBMITTER] == 4 {
        s.pcs[SUBMITTER] = 0;
        s.submits += 1;
    }
    Some(s)
}

/// Explores every interleaving; returns (states seen, a violation if any).
fn explore(variant: Variant) -> (usize, Option<String>) {
    let programs: Vec<Vec<(Loc, u8)>> = (0..3).map(|k| writer_program(variant, k)).collect();
    let start = State { mem: [0; LOCS], copy: 0, buffers: Default::default(), pcs: [0; 4], regs: [0; 3], submits: 0 };
    let mut seen = HashSet::new();
    let mut stack = vec![start];
    while let Some(state) = stack.pop() {
        if !seen.insert(state.clone()) {
            continue;
        }
        let mut next = Vec::new();
        for k in 0..3 {
            if let Some(&op) = programs[k].get(state.pcs[k]) {
                let mut s = state.clone();
                s.buffers[k].push(op);
                s.pcs[k] += 1;
                next.push(s);
            }
        }
        if let Some(s) = submitter_step(variant, &state) {
            next.push(s);
        }
        for k in 0..4 {
            if !state.buffers[k].is_empty() {
                let mut s = state.clone();
                let (loc, v) = s.buffers[k].remove(0);
                s.mem[loc as usize] = v;
                next.push(s);
            }
        }
        if next.is_empty() {
            let mut end = state.clone();
            final_submit(&mut end);
            if end.copy != end.mem[Loc::Data as usize] {
                return (seen.len(), Some(format!("data {} but the copy holds {}", end.mem[Loc::Data as usize], end.copy)));
            }
        }
        stack.extend(next);
    }
    (seen.len(), None)
}

#[test]
fn the_order_used_loses_no_write() {
    let (states, violation) = explore(Variant::Correct);
    assert!(violation.is_none(), "{violation:?}");
    assert!(states > 10_000, "explored only {states} states");
}

#[test]
fn marking_the_summary_first_loses_writes() {
    let (_, violation) = explore(Variant::SummaryFirst);
    assert!(violation.is_some(), "the model should find this order wrong");
}

#[test]
fn clearing_lines_after_the_copy_loses_writes() {
    let (_, violation) = explore(Variant::ClearAfterCopy);
    assert!(violation.is_some(), "the model should find this order wrong");
}
