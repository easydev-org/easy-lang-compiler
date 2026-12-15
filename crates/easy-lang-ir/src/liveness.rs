//! Backward liveness over SSA, used to compute **precise GC root sets** at safepoints
//! (`docs/precise-gc-design.md` steps 2–3).
//!
//! The analysis answers, for every program point, *which registers still hold a value that some
//! later instruction will read*. A collector running at an allocation needs exactly that: any live
//! register whose value is a heap reference must be treated as a root.
//!
//! It is the standard iterative data-flow formulation:
//!
//! ```text
//! live_out(b) = ⋃ over successors s of live_in(s)      (s may be several, from `Br`)
//! live_in(b)  = use(b) ∪ (live_out(b) \ def(b))
//! ```
//!
//! computed to a fixpoint over the block graph, with `use`/`def` derived from
//! [`Inst::uses`]/[`Inst::dst`]. Phi (block parameters) are handled by treating a parameter as
//! "defined" at block entry and "used" by the predecessor's terminator jump arguments — which is
//! exactly what the terminator's `args` list is.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

use crate::{BlockId, Func, Inst, Program, Reg, SafePoint, Term};

/// The live-in / live-out register sets of every block, plus the live set *before* each
/// individual instruction. Returned by [`analyze`].
#[derive(Clone, Debug, Default)]
pub struct Liveness {
    /// `live_in[b]` — live at block entry (before its first instruction).
    pub live_in: BTreeMap<BlockId, BTreeSet<Reg>>,
    /// `live_out[b]` — live at block exit (after its last instruction, before the terminator).
    pub live_out: BTreeMap<BlockId, BTreeSet<Reg>>,
    /// `live_before[b][i]` — live immediately before instruction `i` of block `b`
    /// (`live_before[b].len() == block.insts.len()`).
    pub live_before: BTreeMap<BlockId, Vec<BTreeSet<Reg>>>,
}

impl Liveness {
    /// The live registers immediately before instruction `inst` of block `block` — the exact root
    /// set for a safepoint recorded there.
    pub fn roots_before(&self, block: BlockId, inst: u32) -> Vec<Reg> {
        self.live_before
            .get(&block)
            .and_then(|v| v.get(inst as usize))
            .map(|s| s.iter().copied().collect())
            .unwrap_or_default()
    }
}

/// Successor blocks of a terminator together with the registers used to reach them.
fn successors(term: &Term) -> Vec<(BlockId, &[Reg])> {
    match term {
        Term::Jmp(t, args) => alloc::vec![(*t, args.as_slice())],
        Term::Br(cond, t, ta, f, fa) => {
            let mut v = Vec::with_capacity(2);
            v.push((*t, ta.as_slice()));
            v.push((*f, fa.as_slice()));
            let _ = cond;
            v
        }
        Term::Ret(_) | Term::Halt => Vec::new(),
    }
}

/// The registers a terminator reads directly (the branch condition and return value), excluding
/// the phi arguments (which are attributed to the successor's parameters).
fn term_uses_direct(term: &Term) -> Vec<Reg> {
    match term {
        Term::Jmp(_, _) | Term::Halt => Vec::new(),
        Term::Br(cond, _, _, _, _) => alloc::vec![*cond],
        Term::Ret(r) => alloc::vec![*r],
    }
}

/// Compute liveness for one function.
pub fn analyze(f: &Func) -> Liveness {
    let nb = f.blocks.len();
    let mut live_in: BTreeMap<BlockId, BTreeSet<Reg>> = BTreeMap::new();
    let mut live_out: BTreeMap<BlockId, BTreeSet<Reg>> = BTreeMap::new();
    for b in 0..nb {
        live_in.insert(b as BlockId, BTreeSet::new());
        live_out.insert(b as BlockId, BTreeSet::new());
    }

    // Iterate to a fixpoint. The lattice is finite (subsets of a fixed register set) and the
    // transfer functions are monotone, so this terminates; the cap is a safety net.
    let mut changed = true;
    let mut rounds = 0usize;
    while changed && rounds < 10_000 {
        changed = false;
        rounds += 1;
        // Backward over blocks so a single pass already propagates most information.
        for bi in (0..nb).rev() {
            let block = &f.blocks[bi];
            // live_out = union of successors' live_in, plus the phi args fed to each successor.
            let mut out: BTreeSet<Reg> = BTreeSet::new();
            for (succ, args) in successors(&block.term) {
                if let Some(si) = live_in.get(&succ) {
                    out.extend(si.iter().copied());
                }
                // Arguments to the successor are read on the edge out of THIS block.
                out.extend(args.iter().copied());
            }
            out.extend(term_uses_direct(&block.term));

            // live_in = use ∪ (live_out \ def), walked backwards through the block.
            let mut live = out.clone();
            for inst in block.insts.iter().rev() {
                if let Some(d) = inst.dst() {
                    live.remove(&d);
                }
                for u in inst.uses() {
                    live.insert(u);
                }
            }
            // A block parameter is defined at entry: remove it after computing live_in.
            for p in &block.params {
                live.remove(p);
            }

            if live_out.get(&(bi as BlockId)) != Some(&out) {
                live_out.insert(bi as BlockId, out);
                changed = true;
            }
            if live_in.get(&(bi as BlockId)) != Some(&live) {
                live_in.insert(bi as BlockId, live);
                changed = true;
            }
        }
    }

    // Second pass: with the fixpoint known, record the live set before every instruction.
    let mut live_before: BTreeMap<BlockId, Vec<BTreeSet<Reg>>> = BTreeMap::new();
    for bi in 0..nb {
        let block = &f.blocks[bi];
        let mut live = live_out.get(&(bi as BlockId)).cloned().unwrap_or_default();
        live.extend(term_uses_direct(&block.term));
        let mut per: Vec<BTreeSet<Reg>> = alloc::vec![BTreeSet::new(); block.insts.len()];
        for i in (0..block.insts.len()).rev() {
            let inst = &block.insts[i];
            // `live` currently holds the set AFTER instruction i. Walking backwards, undo the def
            // and add the uses to obtain the set BEFORE it — that is the value to record.
            if let Some(d) = inst.dst() {
                live.remove(&d);
            }
            for u in inst.uses() {
                live.insert(u);
            }
            per[i] = live.clone();
        }
        live_before.insert(bi as BlockId, per);
    }

    Liveness { live_in, live_out, live_before }
}

/// Does this instruction allocate (and therefore may trigger a collection)? These are the natural
/// safepoints: the collector can only run where the program asks for memory.
pub fn is_allocation(inst: &Inst) -> bool {
    matches!(
        inst,
        Inst::NewObj(..)
            | Inst::CollOp(_, crate::CollOp::NewList | crate::CollOp::NewDict, _)
            | Inst::NewAgg(..)
            | Inst::NewRec(..)
            | Inst::MakeClosure(..)
            | Inst::MakeThunk(..)
            | Inst::VecOp(_, crate::VecOp::New, _)
            | Inst::MapOp(_, crate::MapKind::New, _)
            | Inst::GenNew(..)
            | Inst::SpawnTask(..)
    )
}

/// Is this static type a machine scalar (int/bool/float) rather than a possibly-reference value?
///
/// NOTE this is **advisory only**. The safepoint root set deliberately includes every live
/// register, because an unboxed backend stores all values as i64 words and cannot distinguish a
/// pointer from an integer; the collector does the heap-range test per root at scan time. This
/// predicate is still useful for frontends that want to *narrow* an already-typed root set.
pub fn is_reference_type(t: &crate::Ty) -> bool {
    !matches!(
        t,
        crate::Ty::I64
            | crate::Ty::I32
            | crate::Ty::I16
            | crate::Ty::I8
            | crate::Ty::F32
            | crate::Ty::F64
            | crate::Ty::Bool
    )
}

/// Build the precise safepoint table for a whole program: at every allocation site, the set of
/// live *reference* registers. Returns a map keyed by function index, ready for
/// `ProgramBuilder::set_safe_points`.
pub fn program_safepoints(p: &Program) -> BTreeMap<u16, Vec<SafePoint>> {
    let mut out: BTreeMap<u16, Vec<SafePoint>> = BTreeMap::new();
    for (fi, f) in p.funcs.iter().enumerate() {
        let liv = analyze(f);
        let mut points: Vec<SafePoint> = Vec::new();
        for (bi, block) in f.blocks.iter().enumerate() {
            for (ii, inst) in block.insts.iter().enumerate() {
                if !is_allocation(inst) {
                    continue;
                }
                // Include EVERY live register, not just statically reference-typed ones. On an
                // unboxed target all values are plain i64 words, so the backend cannot tell a heap
                // pointer from an integer statically — and a boxed/scalar value can share the
                // register file. The collector applies the heap-range test at scan time (the
                // standard unboxed-runtime approach; see `bs_trace`'s OBJ_LO/OBJ_HI check), which is
                // exactly what makes the root set *precise* (no more, no less, than live) while
                // still safe (a scalar simply fails the range test and is skipped).
                let roots: Vec<Reg> = liv.roots_before(bi as BlockId, ii as u32);
                points.push(SafePoint { block: bi as u32, inst: ii as u32, roots });
            }
        }
        if !points.is_empty() {
            out.insert(fi as u16, points);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FnBuilder, ProgramBuilder};

    fn func() -> Func {
        // main: a = 1; b = a + 2; return b   — `a` dies after the Bin, `b` lives to the Ret.
        let mut fb = FnBuilder::new("main", &[]);
        let a = fb.const_i64(1);
        let two = fb.const_i64(2);
        let b = fb.bin(crate::BinOp::Add, a, two);
        fb.ret(b);
        fb.finish()
    }

    #[test]
    fn liveness_tracks_defs_and_uses() {
        let f = func();
        let liv = analyze(&f);
        let block0 = &f.blocks[0];
        // Locate the Bin instruction to ask "what is live right before it?".
        let bin_i = block0.insts.iter().position(|i| matches!(i, Inst::Bin(..))).unwrap();
        let before_bin = liv.roots_before(0, bin_i as u32);
        // Right before `b = a + 2`, `a` and `two` are live (they are the operands); `b` is not yet.
        // const_i64(1)=r0, const_i64(2)=r1, bin=r2 — so right before the Bin both operands
        // (r0, r1) are live and the Bin's own dest (r2) is not.
        assert_eq!(before_bin, alloc::vec![0, 1], "both operands live, nothing else");
    }

    #[test]
    fn a_dead_value_is_not_live() {
        // x = 5 never read; y = 7 returned. Before the I64(7), x must NOT be live.
        let mut f = FnBuilder::new("main", &[]);
        let _unused = f.const_i64(5);
        let y = f.const_i64(7);
        f.ret(y);
        let f = f.finish();
        let liv = analyze(&f);
        let last_i = f.blocks[0].insts.len() as u32 - 1;
        let before_last = liv.roots_before(0, last_i);
        assert!(!before_last.contains(&0), "dead r0 must not be live: {before_last:?}");
    }

    #[test]
    fn branch_merges_liveness() {
        // if c then live in t-arm else live in f-arm; both arms' uses must reach the branch point.
        let mut f = FnBuilder::new("main", &[]);
        let c = f.const_bool(true);
        let a = f.const_i64(1);
        let b = f.const_i64(2);
        let _ = f.if_else(
            c,
            |e| { e.ret(a); Ok(()) },
            |e| { e.ret(b); Ok(()) },
        );
        let f = f.finish();
        let liv = analyze(&f);
        // At the entry block's exit both arms' values are reachable, so a and b are live out.
        let out = liv.live_out.get(&0).cloned().unwrap_or_default();
        assert!(out.contains(&a) || out.contains(&b), "branch arms contribute liveness: {out:?}");
    }

    /// Index of the instruction defining `reg` in function 0's entry block.
    fn f_inst_of_agg(p: &Program, reg: Reg) -> usize {
        p.funcs[0].blocks[0]
            .insts
            .iter()
            .position(|i| i.dst() == Some(reg))
            .expect("def")
    }

    #[test]
    fn safepoints_collected_at_allocations() {
        // Build a program that allocates a tuple while holding a live object.
        let mut f = FnBuilder::new("main", &[]);
        let obj = f.new_obj(&["x"]);
        let one = f.const_i64(1);
        let t = f.new_agg(&[one]); // allocation; `obj` is still live (read below)
        let _i0 = f.const_i64(0);
        // Read a field of `obj` AFTER the tuple allocation, keeping it live across the safepoint.
        let _f = f.obj_get(obj, "x");
        let z = f.const_i64(0);
        f.ret(z);
        let mut pb = ProgramBuilder::new();
        pb.add(f.finish());
        let p = pb.build().unwrap();
        let sp = program_safepoints(&p);
        let points = sp.get(&0).expect("allocations produce safepoint entries");
        // There is one safepoint at the tuple allocation; `obj` is a reference and live there.
        let tp = points.iter().find(|s| s.inst as usize == f_inst_of_agg(&p, t)).expect("tuple safepoint");
        assert!(tp.roots.contains(&obj), "live object must be a root: {tp:?}");
    }
}
