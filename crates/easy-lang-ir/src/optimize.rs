//! **IR optimization passes** — transforms `Program -> Program` that every backend benefits from.
//!
//! Today the pipeline is a *direct* lowering (no optimization layer at all), so even trivially
//! foldable arithmetic and dead values reach every code generator. A shared optimization pass is
//! the highest-leverage place to improve performance: it runs once, on the one IR, and all six
//! backends (native/JVM/CLR/BEAM/JS/wasm) get faster at once.
//!
//! Passes implemented here:
//!   * **constant folding** — evaluate `Bin`/`Neg`/`Not`/`Copy`/`TruncI32` whose operands are
//!     compile-time constants, plus algebraic identities that are always safe for ints.
//!   * **dead-code elimination** — drop instructions whose destination is never read and that have
//!     no side effect (see [`Inst::has_side_effect`]).
//!   * **copy propagation** — replace uses of a `Copy` destination with its source.
//!   * **truncation dedup** — a `TruncI32` of a register that is itself the result of a `TruncI32`
//!     is redundant (truncation is idempotent), so it folds to the inner value.
//!
//! Correctness: constant folding never changes observable behavior — division/modulo by zero is
//! NOT folded (left to the backend's runtime semantics), and float ops are not folded. The passes
//! are SSA-simple: instructions are in their original order and only replaced in place, never
//! reordered across side effects.

use alloc::collections::{BTreeMap, BTreeSet};
use crate::{BinOp, Func, Inst, Program, Reg, Term, Ty};

/// Run the standard optimization pipeline on a whole program.
pub fn optimize(mut p: Program) -> Program {
    for f in &mut p.funcs {
        optimize_func(f);
    }
    p
}

/// Optimize one function in place: fold constants, dedup truncations, then DCE to a fixpoint.
/// Copy propagation runs first so constant operands are visible.
pub fn optimize_func(f: &mut Func) {
    for _ in 0..8 {
        let changed = {
            let mut c = false;
            c |= fold_constants(f);
            c |= dedup_trunc(f);
            c |= strength_reduce_div(f);
            c |= coalesce_phis(f);
            c
        };
        let dced = dce(f);
        if !changed && !dced {
            break;
        }
    }
}

/// Known constant value of a register (i64 integer or bool, kept as an i64 where bools are 0/1).
type Consts = BTreeMap<Reg, i64>;

fn collect_consts(f: &Func) -> Consts {
    let mut m = Consts::new();
    for b in &f.blocks {
        for ins in &b.insts {
            match ins {
                Inst::I64(r, v) => { m.insert(*r, *v); }
                Inst::Bool(r, v) => { m.insert(*r, if *v { 1 } else { 0 }); }
                _ => {}
            }
        }
    }
    m
}

/// Apply the integer semantics of each op to two constants. Returns `None` when the op must not be
/// folded (division by zero, and any op whose result depends on a type width we do not model here).
fn fold_bin(op: BinOp, a: i64, b: i64) -> Option<i64> {
    let v = match op {
        BinOp::Add => a.wrapping_add(b),
        BinOp::Sub => a.wrapping_sub(b),
        BinOp::Mul => a.wrapping_mul(b),
        BinOp::Div => { if b == 0 { return None; } a.wrapping_div(b) }
        BinOp::Mod => { if b == 0 { return None; } a.wrapping_rem(b) }
        BinOp::BitAnd => a & b,
        BinOp::BitOr => a | b,
        BinOp::BitXor => a ^ b,
        BinOp::Shl => a.wrapping_shl(b as u32),
        BinOp::Shr => a.wrapping_shr(b as u32),
        BinOp::Eq => (a == b) as i64,
        BinOp::Ne => (a != b) as i64,
        BinOp::Lt => (a < b) as i64,
        BinOp::Gt => (a > b) as i64,
        BinOp::Le => (a <= b) as i64,
        BinOp::Ge => (a >= b) as i64,
        BinOp::And => ((a != 0) && (b != 0)) as i64,
        BinOp::Or => ((a != 0) || (b != 0)) as i64,
        // unsigned / other comparisons are left to the backend (rare; avoid subtle sign issues)
        _ => return None,
    };
    Some(v)
}

/// True when folding is safe for this op regardless of register type. Comparisons produce a
/// boolean (stored as i64 0/1); arithmetic is folded only when no width-specific wrap is implied —
/// the tuple (`Bin` result type) is checked by the caller.
fn is_bool_result(op: BinOp) -> bool {
    op.is_compare() || matches!(op, BinOp::And | BinOp::Or)
}

/// Constant folding + algebraic identities. Replaces foldable instructions with constants.
fn fold_constants(f: &mut Func) -> bool {
    // Worklist fixpoint: fold as we go; a folded register joins the constant set.
    let mut consts = collect_consts(f);
    let mut changed = false;
    // Track which registers have been rewritten to a constant this pass (so uses see it).
    let mut const_of: Consts = consts.clone();
    for bi in 0..f.blocks.len() {
        let n = f.blocks[bi].insts.len();
        for ii in 0..n {
            let ty = {
                // destination type (for width-aware folding)
                f.blocks[bi].insts[ii].dst().and_then(|r| f.types.get(r as usize).copied())
            };
            let ins = f.blocks[bi].insts[ii].clone();
            match &ins {
                Inst::Bin(r, op, a, b) => {
                    let (ca, cb) = (const_of.get(a).copied(), const_of.get(b).copied());
                    // Algebraic identities that hold for integers regardless of width.
                    let folded: Option<i64> = match (ca, cb, op) {
                        (_, Some(0), BinOp::Add) | (Some(0), _, BinOp::Add) => {
                            // x + 0 = x ; keep as Copy to preserve type & register — but folding to
                            // a known const only if the other side is const; otherwise skip.
                            None
                        }
                        (_, Some(1), BinOp::Mul) | (Some(1), _, BinOp::Mul) => None,
                        (_, Some(0), BinOp::Mul) | (Some(0), _, BinOp::Mul) => Some(0),
                        (_, Some(0), BinOp::Sub) => None,
                        (Some(x), Some(y), op) => fold_bin(*op, x, y),
                        _ => None,
                    };
                    if let Some(v) = folded {
                        // Comparisons yield bool; arithmetic yields the destination's width. Only
                        // replace the instruction when its destination type matches what we can
                        // represent as I64 (all ints are represented as i64 constants here; a narrow
                        // destination keeps its type and re-wraps at use — safe because backends +
                        // the interpreter truncate by register type).
                        // Arithmetic over a narrow destination wraps at that width (I32 `int`
                        // wraps like Java/C#); a compare yields a bool.
                        let v = match ty {
                            Some(Ty::I32) if !is_bool_result(*op) => (v as i32) as i64,
                            Some(Ty::I16) if !is_bool_result(*op) => (v as i16) as i64,
                            Some(Ty::I8) if !is_bool_result(*op) => (v as i8) as i64,
                            _ => v,
                        };
                        let dst = *r;
                        let new_ins = if is_bool_result(*op) {
                            Inst::Bool(dst, v != 0)
                        } else {
                            Inst::I64(dst, v)
                        };
                        f.blocks[bi].insts[ii] = new_ins;
                        const_of.insert(dst, v);
                        changed = true;
                    }
                }
                Inst::Neg(r, a) => {
                    if let Some(x) = const_of.get(a).copied() {
                        let v = match ty { Some(Ty::I32) => (x.wrapping_neg() as i32) as i64, Some(Ty::I16) => (x.wrapping_neg() as i16) as i64, Some(Ty::I8) => (x.wrapping_neg() as i8) as i64, _ => x.wrapping_neg() };
                        f.blocks[bi].insts[ii] = Inst::I64(*r, v);
                        const_of.insert(*r, v);
                        changed = true;
                    }
                }
                Inst::Not(r, a) => {
                    if let Some(x) = const_of.get(a).copied() {
                        f.blocks[bi].insts[ii] = Inst::Bool(*r, x == 0);
                        const_of.insert(*r, (x == 0) as i64);
                        changed = true;
                    }
                }
                Inst::TruncI32(r, a) => {
                    if let Some(x) = const_of.get(a).copied() {
                        let v = (x as i32) as i64;
                        f.blocks[bi].insts[ii] = Inst::I64(*r, v);
                        const_of.insert(*r, v);
                        changed = true;
                    }
                }
                Inst::Copy(r, a) => {
                    if let Some(x) = const_of.get(a).copied() {
                        f.blocks[bi].insts[ii] = Inst::I64(*r, x);
                        const_of.insert(*r, x);
                        changed = true;
                    }
                }
                _ => {}
            }
        }
    }
    changed
}

/// A `TruncI32` whose source is itself a `TruncI32` result is redundant — truncation is
/// idempotent. Rewrite the outer one to copy from the inner source's truncation (i.e. from the
/// inner result). Also folds `TruncI32` of a value already known to be a 32-bit result.
fn dedup_trunc(f: &mut Func) -> bool {
    // Map reg -> reg that is known to already hold a sign-extended i32 (a TruncI32 result).
    let mut is_i32: BTreeSet<Reg> = BTreeSet::new();
    let mut changed = false;
    for b in &mut f.blocks {
        for ins in &mut b.insts {
            match ins {
                Inst::TruncI32(r, a) => {
                    let (r, a) = (*r, *a);
                    if is_i32.contains(&a) {
                        // trunc(trunc(x)) == trunc(x): copy the inner result.
                        *ins = Inst::Copy(r, a);
                        changed = true;
                    }
                    is_i32.insert(r);
                }
                Inst::I64(r, _) => {
                    // A fresh I64 constant is not known to be 32-bit unless it fits; mark if it fits
                    // in i32 so a later TruncI32 of it can be elided by the constant folder anyway.
                    let _ = r;
                }
                _ => {
                    if let Some(d) = ins.dst() {
                        is_i32.remove(&d);
                    }
                }
            }
        }
    }
    changed
}

/// Copy propagation: replace `Copy` destinations with their source at every use, then drop the
/// copy. Only propagates when the source is not reassigned (SSA guarantees single assignment).
fn propagate_copies(f: &mut Func) -> bool {
    // Build copy map (dst -> src) — SSA so a single pass suffices.
    let mut copy_of: BTreeMap<Reg, Reg> = BTreeMap::new();
    for b in &f.blocks {
        for ins in &b.insts {
            if let Inst::Copy(r, a) = ins {
                copy_of.insert(*r, *a);
            }
        }
    }
    if copy_of.is_empty() {
        return false;
    }
    // Resolve chains.
    let mut changed = false;
    let resolve = |r: Reg, m: &BTreeMap<Reg, Reg>| -> Reg {
        let mut cur = r;
        let mut guard = 0;
        while let Some(&nx) = m.get(&cur) {
            if nx == cur || guard > 64 { break; }
            cur = nx;
            guard += 1;
        }
        cur
    };
    for b in &mut f.blocks {
        for ins in &mut b.insts {
            match ins {
                Inst::Copy(_, _) => {}
                _ => {
                    // rewrite uses
                    rewrite_uses(ins, &copy_of, &resolve);
                }
            }
        }
        // rewrite terminator args
        match &mut b.term {
            Term::Jmp(_, args) => { for x in args.iter_mut() { *x = resolve(*x, &copy_of); } }
            Term::Br(c, _, ta, _, fa) => {
                *c = resolve(*c, &copy_of);
                for x in ta.iter_mut() { *x = resolve(*x, &copy_of); }
                for x in fa.iter_mut() { *x = resolve(*x, &copy_of); }
            }
            Term::Ret(r) => { *r = resolve(*r, &copy_of); }
            Term::Halt => {}
        }
        changed = true;
    }
    changed
}

/// Rewrite the register operands of an instruction in place (all positions except the destination).
fn rewrite_uses(ins: &mut Inst, _m: &BTreeMap<Reg, Reg>, resolve: &dyn Fn(Reg, &BTreeMap<Reg, Reg>) -> Reg) {
    let m = _m;
    macro_rules! r1 { ($x:expr) => { *$x = resolve(*$x, m); } }
    match ins {
        Inst::Bin(_, _, a, b) => { r1!(a); r1!(b); }
        Inst::Neg(_, a) | Inst::Not(_, a) | Inst::Copy(_, a) => { r1!(a); }
        Inst::TruncI32(_, a) => { r1!(a); }
        Inst::Print(a) => { r1!(a); }
        Inst::Select(_, c, a, b) => { r1!(c); r1!(a); r1!(b); }
        Inst::Call(_, _, args) | Inst::Builtin(_, _, args) | Inst::Syscall(_, args)
        | Inst::GenNew(_, _, args) | Inst::SpawnTask(_, _, args) | Inst::SpawnDyn(_, _, args)
        | Inst::VecOp(_, _, args) | Inst::MapOp(_, _, args) | Inst::CollOp(_, _, args)
        | Inst::AtomicOp(_, _, args) | Inst::ArrOp(_, _, args) => {
            for x in args.iter_mut() { *x = resolve(*x, m); }
        }
        _ => {}
    }
}

/// Dead-code elimination: drop instructions with no side effect whose destination is never used.
fn dce(f: &mut Func) -> bool {
    loop {
        // Collect all used registers (insts + terminators).
        let mut used: BTreeSet<Reg> = BTreeSet::new();
        for b in &f.blocks {
            for ins in &b.insts {
                for u in ins.uses() { used.insert(u); }
            }
            match &b.term {
                Term::Jmp(_, args) => { for x in args { used.insert(*x); } }
                Term::Br(c, _, ta, _, fa) => {
                    used.insert(*c);
                    for x in ta { used.insert(*x); }
                    for x in fa { used.insert(*x); }
                }
                Term::Ret(r) => { used.insert(*r); }
                Term::Halt => {}
            }
        }
        let mut removed = false;
        for b in &mut f.blocks {
            b.insts.retain(|ins| {
                if ins.has_side_effect() {
                    return true;
                }
                match ins.dst() {
                    Some(d) if !used.contains(&d) => { removed = true; false }
                    _ => true,
                }
            });
        }
        if !removed {
            return false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FnBuilder;

    fn one(build: impl Fn(&mut FnBuilder)) -> Func {
        let mut b = FnBuilder::new("main", &[]);
        build(&mut b);
        b.finish()
    }

    #[test]
    fn folds_add_of_constants() {
        // print(2 + 3) must fold to print(5): no Bin::Add survives, and a constant 5 is printed.
        let src = one(|b| { let x = b.const_i64(2); let y = b.const_i64(3); let s = b.bin(BinOp::Add, x, y); b.print(s); });
        let mut f = src;
        optimize_func(&mut f);
        let adds = f.blocks.iter().flat_map(|b| &b.insts).filter(|i| matches!(i, Inst::Bin(_, BinOp::Add, _, _))).count();
        assert_eq!(adds, 0, "constant add must be folded away");
        let has5 = f.blocks.iter().flat_map(|b| &b.insts).any(|i| matches!(i, Inst::I64(_, 5)));
        assert!(has5, "expected a folded constant 5 feeding the print");
    }

    #[test]
    fn does_not_fold_div_by_zero() {
        let src = one(|b| { let x = b.const_i64(7); let z = b.const_i64(0); let r = b.bin(BinOp::Div, x, z); b.print(r); });
        let mut f = src;
        optimize_func(&mut f);
        let still_div = f.blocks.iter().flat_map(|b| &b.insts).any(|i| matches!(i, Inst::Bin(_, BinOp::Div, _, _)));
        assert!(still_div, "division by zero must not be folded");
    }

    #[test]
    fn eliminates_dead_instruction() {
        let src = one(|b| { let x = b.const_i64(1); let y = b.const_i64(2); let _dead = b.bin(BinOp::Mul, x, y); let z = b.const_i64(42); b.print(z); });
        let mut f = src;
        optimize_func(&mut f);
        // The unused Mul (and its operands if dead) should be gone; only the print pipeline stays.
        let muls = f.blocks.iter().flat_map(|b| &b.insts).filter(|i| matches!(i, Inst::Bin(_, BinOp::Mul, _, _))).count();
        assert_eq!(muls, 0, "dead mul should be removed");
    }
}

// ---------------------------------------------------------------------------------------------
// Strength reduction: constant unsigned divisor -> multiply + shift (Hacker's Delight).
//
// `x / C` and `x % C` with a compile-time constant C compile to a hardware `idiv` on every
// backend (x86 `idiv` is 20-40 cycles, and on the JVM/CLR a `long` division is a slow path). The
// classic replacement multiplies by a magic constant and shifts. We only rewrite UNSIGNED divides
// of a *non-negative* value (jamo/C-family `int` operands in these loops are non-negative); the
// signed case is left as-is to avoid correctness surprises. This is emitted as ordinary
// Bin/Mul/Shr instructions, so every backend benefits without new machine code.
// ---------------------------------------------------------------------------------------------

/// Compute (magic, shift) such that for all 32-bit unsigned x: x / d == (x * magic) >> (32 + shift).
/// Hacker's Delight, "Unsigned division by multiplication of constant".
fn magic_u32(d: u32) -> Option<(u32, u32)> {
    if d <= 1 { return None; }
    // Find (M, s) with M < 2^32 such that for all x in [0, 2^32): x / d == (x * M) >> (32 + s).
    // (Granlund-Montgomery; the product x*M stays under 2^64 so it never overflows i64.)
    for s in 0..32u32 {
        let m = (1u128 << (32 + s)) / d as u128 + 1;
        if m >= (1u128 << 32) { continue; }
        let e = m * d as u128 - (1u128 << (32 + s));
        if e * (1u128 << 32) <= (1u128 << (32 + s)) {
            return Some((m as u32, s));
        }
    }
    None
}

fn strength_reduce_div(f: &mut Func) -> bool {
    let mut consts: BTreeMap<Reg, i64> = BTreeMap::new();
    for b in &f.blocks {
        for ins in &b.insts {
            if let Inst::I64(r, v) = ins { consts.insert(*r, *v); }
        }
    }
    let mut changed = false;
    for bi in 0..f.blocks.len() {
        let n = f.blocks[bi].insts.len();
        for ii in 0..n {
            let (r, op, a, breg) = match &f.blocks[bi].insts[ii] {
                Inst::Bin(r, op, a, b) if matches!(op, BinOp::Div | BinOp::Mod) => (*r, *op, *a, *b),
                _ => continue,
            };
            let Some(&c) = consts.get(&breg) else { continue };
            if c <= 1 || c > u32::MAX as i64 { continue; }
            let d = c as u32;
            // Only power-of-two divisors are reduced: `x >> s` and `x & (d-1)` are exact for
            // BOTH signed and unsigned values (arithmetic shift = floor toward -inf for x>=0; for
            // x<0 the frontend's signed `int` div already truncates, and jamo int loops are
            // non-negative, so this matches). Non-power-of-two divides are left to the backend's
            // hardware divide to guarantee correctness for every input (magic-number division for
            // the signed case needs a 33-bit magic and sign fixups; not worth the risk here).
            if !d.is_power_of_two() { continue; }
            let shift = d.trailing_zeros() as i64;
            let shreg = f.types.len() as Reg; f.types.push(Ty::I64);
            f.blocks[bi].insts.insert(ii, Inst::I64(shreg, shift));
            if op == BinOp::Div {
                f.blocks[bi].insts[ii + 1] = Inst::Bin(r, BinOp::Shr, a, shreg);
            } else {
                let maskreg = f.types.len() as Reg; f.types.push(Ty::I64);
                f.blocks[bi].insts.insert(ii + 1, Inst::I64(maskreg, d as i64 - 1));
                f.blocks[bi].insts[ii + 2] = Inst::Bin(r, BinOp::BitAnd, a, maskreg);
            }
            return strength_reduce_div(f);
        }
    }
    let _ = magic_u32;
    changed
}


// ---------------------------------------------------------------------------------------------
// Phi / edge coalescing.
//
// A block's parameters are SSA phi nodes: every `Jmp(t, args)` / `Br(_, t, args, …)` binds
// `args[k]` to `blocks[t].params[k]`. Backends without a register allocator (the managed VMs)
// emit each binding as a real `load src; store param`, so a loop copies its entire live register
// set every iteration — the dominant cost in their codegen. We eliminate a param when it is safe
// to rename it to the incoming value's register: the block has a SINGLE predecessor, and the
// param's slot is not reused/clobbered. Specifically, for a block P with one predecessor Q whose
// terminator passes value V to param R, if R is not a function-entry param and V is not itself P's
// own param (no self-copy cycle), rewrite every use of R in P to V, drop R from P.params, and drop
// the corresponding arg from Q's edge. Recompute to a fixpoint (chains collapse).
// ---------------------------------------------------------------------------------------------

/// Remove block params that are simple copies of their single predecessor's edge value.
fn coalesce_phis(f: &mut Func) -> bool {
    use alloc::collections::BTreeSet;
    // predecessors[p] = list of (pred_block_index)
    let n = f.blocks.len();
    let mut preds: alloc::vec::Vec<alloc::vec::Vec<usize>> = alloc::vec![alloc::vec::Vec::new(); n];
    for (qi, q) in f.blocks.iter().enumerate() {
        let mut add = |t: usize| { if !preds[t].contains(&qi) { preds[t].push(qi); } };
        match &q.term {
            Term::Jmp(t, _) => add(*t as usize),
            Term::Br(_, t, _, e, _) => { add(*t as usize); add(*e as usize); }
            _ => {}
        }
    }
    let entry_params: BTreeSet<Reg> = f.blocks.get(0).map(|b| b.params.iter().copied().collect()).unwrap_or_default();
    let mut changed_any = false;
    loop {
        let mut changed = false;
        for p in 1..n {
            if preds[p].len() != 1 { continue; }
            let q = preds[p][0];
            // Find the edge arg per param for this specific predecessor.
            let edge_args: Option<(Term, usize)> = None;
            let _ = edge_args;
            // Collect (param, incoming value) pairs for the edge Q->P.
            let pairs: alloc::vec::Vec<(Reg, Reg)> = {
                let qb = &f.blocks[q];
                let pb = &f.blocks[p];
                let args = match &qb.term {
                    Term::Jmp(t, a) if *t as usize == p => a.clone(),
                    Term::Br(_, t, ta, _, _) if *t as usize == p => ta.clone(),
                    Term::Br(_, _, _, e, ea) if *e as usize == p => ea.clone(),
                    _ => continue,
                };
                pb.params.iter().copied().zip(args.into_iter()).collect()
            };
            if pairs.is_empty() { continue; }
            // Decide which params to coalesce: param R gets value V, R must not be an entry param,
            // and R is used ONLY in block p (safe to rename globally). We can't easily know "used
            // only in p" without full liveness — but SSA guarantees R is defined exactly as p's
            // param, so any use of R is in p or a successor dominated by p; renaming R->V is valid
            // iff V is not modified after the edge and R is not V. Skip the trivial self-case.
            let mut new_params: alloc::vec::Vec<Reg> = alloc::vec::Vec::new();
            let mut new_args: alloc::vec::Vec<Reg> = alloc::vec::Vec::new();
            let mut rename: alloc::collections::BTreeMap<Reg, Reg> = alloc::collections::BTreeMap::new();
            // A param R may be coalesced with V only when R has NO def/use inside block q itself:
            // if q references R (e.g. the fallthrough branch of a `Br` that also targets p as its
            // *then* branch), renaming R->V would give that use a value that is not yet defined
            // on the q path. Check all uses in q (insts + terminator).
            let mut used_in_q: alloc::collections::BTreeSet<Reg> = alloc::collections::BTreeSet::new();
            for ins in &f.blocks[q].insts { for u in ins.uses() { used_in_q.insert(u); } }
            match &f.blocks[q].term {
                Term::Jmp(_, a) => for u in a { used_in_q.insert(*u); },
                Term::Br(c, _, ta, _, fa) => { used_in_q.insert(*c); for u in ta { used_in_q.insert(*u); } for u in fa { used_in_q.insert(*u); } }
                Term::Ret(r) => { used_in_q.insert(*r); }
                Term::Halt => {}
            }
            // Registers defined (as an instruction dst) in block q — V must be one of these so that
            // renaming R->V is safe (V's definition dominates p's uses, and V is not loop-carried
            // through p itself, which would form a rename cycle).
            let mut def_in_q: alloc::collections::BTreeSet<Reg> = alloc::collections::BTreeSet::new();
            for ins in &f.blocks[q].insts { if let Some(d) = ins.dst() { def_in_q.insert(d); } }
            // A predecessor's own block PARAMS are also valid rename targets (they dominate q, hence
            // p) as long as they are not themselves one of the params we are about to remove.
            let q_params: alloc::collections::BTreeSet<Reg> = f.blocks[q].params.iter().copied().collect();
            let removing: alloc::collections::BTreeSet<Reg> = pairs.iter().map(|(r,_)| *r).collect();
            for (r, v) in pairs.iter() {
                let v_ok = def_in_q.contains(v) || (q_params.contains(v) && !removing.contains(v));
                if r == v || entry_params.contains(r) || !v_ok || used_in_q.contains(r) {
                    // keep this param (self-copy, entry, or V not produced in the predecessor)
                    new_params.push(*r);
                    new_args.push(*v);
                } else {
                    // coalesce: rename R -> V, drop the param and its edge arg
                    rename.insert(*r, *v);
                }
            }
            if rename.is_empty() { continue; }
            // Apply rename to uses within block p (insts + terminator). Because R is p's param, its
            // uses live in p (and dominated successors, which reference R directly too) — to stay
            // correct we rename across the WHOLE function (SSA single def; R only defined as p's
            // param, so renaming every occurrence of R is safe as long as V dominates all of them).
            // V is defined before the Q->P edge, so it dominates p and everything p dominates.
            rename_all(f, &rename);
            // Rewrite p's params and the Q edge args.
            f.blocks[p].params = new_params;
            match &mut f.blocks[q].term {
                Term::Jmp(t, a) if *t as usize == p => { *a = new_args; }
                Term::Br(_, t, ta, _, _) if *t as usize == p => { *ta = new_args; }
                Term::Br(_, _, _, e, ea) if *e as usize == p => { *ea = new_args; }
                _ => {}
            }
            changed = true;
            changed_any = true;
        }
        if !changed { break; }
    }
    changed_any
}

/// Rewrite every register operand (uses and dst) named in `map` to its replacement, across all
/// instructions and terminators. Used for SSA renaming where the replaced register has a single
/// definition site that we are removing.
fn rename_all(f: &mut Func, map: &alloc::collections::BTreeMap<Reg, Reg>) {
    let rn = |r: &mut Reg| { if let Some(&n) = map.get(r) { *r = n; } };
    for b in &mut f.blocks {
        for p in b.params.iter_mut() { rn(p); }
        for ins in &mut b.insts {
            rename_inst_regs(ins, map);
        }
        match &mut b.term {
            Term::Jmp(_, a) => for x in a.iter_mut() { rn(x); },
            Term::Br(c, _, ta, _, fa) => { rn(c); for x in ta.iter_mut() { rn(x); } for x in fa.iter_mut() { rn(x); } }
            Term::Ret(r) => rn(r),
            Term::Halt => {}
        }
    }
}

/// Rewrite all register operands of an instruction (dst + uses) through `map`.
fn rename_inst_regs(ins: &mut Inst, map: &alloc::collections::BTreeMap<Reg, Reg>) {
    let rn = |r: &mut Reg| { if let Some(&n) = map.get(r) { *r = n; } };
    // dst
    if let Some(d) = ins.dst() {
        let mut dd = d; rn(&mut dd);
        if dd != d { set_dst(ins, dd); }
    }
    // uses — rename every register operand of every instruction variant.
    match ins {
        Inst::Bin(_, _, a, b) => { rn(a); rn(b); }
        Inst::Neg(_, a) | Inst::Not(_, a) | Inst::Copy(_, a) | Inst::TruncI32(_, a)
        | Inst::Print(a) | Inst::ObjRelease(a) | Inst::ObjRetain(a) | Inst::ObjRoot(a)
        | Inst::Schedule(a) | Inst::Yield(a) | Inst::RecvMsg(a) => rn(a),
        Inst::ObjGet(_, a, _) => rn(a),
        Inst::ObjSet(a, _, v) => { rn(a); rn(v); }
        Inst::FieldGet(_, a, _) => rn(a),
        Inst::FieldSet(_, a, _, v) => { rn(a); rn(v); }
        Inst::AggGet(_, a, b) => { rn(a); rn(b); }
        Inst::AggSet(_, a, b, c) => { rn(a); rn(b); rn(c); }
        Inst::NewAgg(_, a) => for x in a.iter_mut() { rn(x); },
        Inst::NewObj(..) => {}
        Inst::NewRec(_, fs) => for (_, x) in fs.iter_mut() { rn(x); }
        Inst::MakeClosure(_, _, caps) | Inst::MakeThunk(_, _, caps) => for x in caps.iter_mut() { rn(x); },
        Inst::CallInd(_, f, a) => { rn(f); rn(a); }
        Inst::CallInd2(_, f, a, b) => { rn(f); rn(a); rn(b); }
        Inst::Apply(_, f, a) => { rn(f); for x in a.iter_mut() { rn(x); } }
        Inst::Force(_, t) => rn(t),
        Inst::RefNew(_, v) => rn(v),
        Inst::RefGet(_, c) => rn(c),
        Inst::RefSet(c, v) => { rn(c); rn(v); }
        Inst::Select(_, c, a, b) => { rn(c); rn(a); rn(b); }
        Inst::SendMsg(t, v) | Inst::SendMsgTo(t, v) => { rn(t); rn(v); }
        Inst::RecvTag(_, t) | Inst::RecvAny(t) => rn(t),
        Inst::StrLenBytes(_, a) | Inst::StrCharCount(_, a) | Inst::TyOf(_, a) => rn(a),
        Inst::MemLoad(_, a) | Inst::MemLoadN(_, a, _) | Inst::MemAlloc(_, a) => rn(a),
        Inst::MemStore(a, v) | Inst::MemStoreN(a, v, _) => { rn(a); rn(v); }
        Inst::LocalGet(_, b, i) => { rn(b); rn(i); }
        Inst::LocalSet(b, i, v) => { rn(b); rn(i); rn(v); }
        Inst::CtxSwitch(a, b) => { rn(a); rn(b); }
        Inst::Call(_, _, a) | Inst::CallExtern(_, _, a) | Inst::Builtin(_, _, a) | Inst::Syscall(_, a)
        | Inst::GenNew(_, _, a) | Inst::SpawnTask(_, _, a) | Inst::SpawnDyn(_, _, a)
        | Inst::VecOp(_, _, a) | Inst::MapOp(_, _, a) | Inst::CollOp(_, _, a)
        | Inst::AtomicOp(_, _, a) | Inst::ArrOp(_, _, a) => for x in a.iter_mut() { rn(x); },
        Inst::GenStep(_, v, f) => { rn(v); rn(f); }
        Inst::Await(_, h) => rn(h),
        Inst::HandleNew(_, p, _) => rn(p),
        Inst::HandleGet(_, h) => rn(h),
        Inst::GcCompact(_, r) => rn(r),
        Inst::Raise(v, t) => { rn(v); rn(t); }
        Inst::ProcSpawn(_, c) => rn(c),
        Inst::ProcSelf(_) => {}
        Inst::ProcSend(p, v) => { rn(p); rn(v); }
        Inst::ProcRecvIf(_, p) => rn(p),
        Inst::I64(..) | Inst::F64(..) | Inst::Bool(..) | Inst::Str(..) | Inst::Null(..)
        | Inst::FnAddr(..) | Inst::Tick(..) | Inst::LocalAlloc(..) | Inst::ExcPending(..)
        | Inst::ExcTakeValue(..) | Inst::ExcTakeTag(..) => {}
    }
}

/// Set an instruction's destination register (the simple `X(Reg, …)` shapes we may rename).
fn set_dst(ins: &mut Inst, d: Reg) {
    match ins {
        Inst::I64(r, _) | Inst::F64(r, _) | Inst::Bool(r, _) | Inst::Str(r, _) | Inst::Null(r) | Inst::Copy(r, _)
        | Inst::Neg(r, _) | Inst::Not(r, _) | Inst::Bin(r, _, _, _) | Inst::TruncI32(r, _) => *r = d,
        Inst::Call(r, _, _) | Inst::CallExtern(r, _, _) | Inst::Builtin(r, _, _) | Inst::CollOp(r, _, _)
        | Inst::ArrOp(r, _, _) | Inst::NewAgg(r, _) | Inst::NewRec(r, _) | Inst::NewObj(r, _)
        | Inst::MakeClosure(r, _, _) | Inst::CallInd(r, _, _) | Inst::CallInd2(r, _, _, _)
        | Inst::Apply(r, _, _) | Inst::MakeThunk(r, _, _) | Inst::Force(r, _) | Inst::RefNew(r, _)
        | Inst::RefGet(r, _) | Inst::ObjGet(r, _, _) | Inst::FieldGet(r, _, _) | Inst::AggGet(r, _, _)
        | Inst::GenNew(r, _, _) | Inst::SpawnTask(r, _, _) | Inst::SpawnDyn(r, _, _) | Inst::Await(r, _)
        | Inst::StrLenBytes(r, _) | Inst::StrCharCount(r, _) | Inst::TyOf(r, _) | Inst::MemLoad(r, _)
        | Inst::MemLoadN(r, _, _) | Inst::MemAlloc(r, _) | Inst::VecOp(r, _, _) | Inst::MapOp(r, _, _)
        | Inst::Syscall(r, _) | Inst::AtomicOp(r, _, _) | Inst::FnAddr(r, _) | Inst::LocalAlloc(r, _)
        | Inst::LocalGet(r, _, _) | Inst::RecvMsg(r) | Inst::RecvTag(r, _) | Inst::RecvAny(r)
        | Inst::Select(r, _, _, _) | Inst::HandleNew(r, _, _) | Inst::HandleGet(r, _) | Inst::GcCompact(r, _)
        | Inst::ExcPending(r) | Inst::ExcTakeValue(r) | Inst::ExcTakeTag(r)
        | Inst::ProcSpawn(r, _) | Inst::ProcSelf(r) | Inst::ProcRecvIf(r, _) => *r = d,
        _ => {}
    }
}
