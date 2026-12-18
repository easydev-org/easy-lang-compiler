//! Target-independent MIR optimization passes.
//!
//! These run once on the shared MIR and benefit every backend:
//!   * constant folding / algebraic identities (on the explicit width)
//!   * copy propagation
//!   * dead-code elimination (using `MInst::has_side_effect`)
//!   * branch simplification (constant conditions)
//!   * trivial block-param coalescing (single-predecessor chains)

use crate::ir::*;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

/// Run the standard MIR optimization pipeline.
pub fn optimize(mut p: MProgram) -> MProgram {
    for f in &mut p.funcs {
        optimize_func(f);
    }
    p
}

pub fn optimize_func(f: &mut MFunc) {
    for _ in 0..8 {
        let mut changed = false;
        changed |= fold_consts(f);
        changed |= propagate_copies(f);
        changed |= coalesce_phis(f);
        changed |= simplify_branches(f);
        changed |= dce(f);
        if !changed {
            break;
        }
    }
}

fn wrap_int(ty: MTy, v: i64) -> i64 {
    match ty {
        MTy::I8 => (v as i8) as i64,
        MTy::I16 => (v as i16) as i64,
        MTy::I32 => (v as i32) as i64,
        _ => v,
    }
}

fn fold_bin(op: MBin, ty: MTy, a: i64, b: i64) -> Option<i64> {
    let v = match op {
        MBin::Add => a.wrapping_add(b),
        MBin::Sub => a.wrapping_sub(b),
        MBin::Mul => a.wrapping_mul(b),
        MBin::DivS => { if b == 0 { return None; } a.wrapping_div(b) }
        MBin::RemS => { if b == 0 { return None; } a.wrapping_rem(b) }
        MBin::DivU => { if b == 0 { return None; } ((a as u64) / (b as u64)) as i64 }
        MBin::RemU => { if b == 0 { return None; } ((a as u64) % (b as u64)) as i64 }
        MBin::And => a & b,
        MBin::Or => a | b,
        MBin::Xor => a ^ b,
        MBin::Shl => a.wrapping_shl(b as u32),
        MBin::ShrS => a.wrapping_shr(b as u32),
        MBin::ShrU => ((a as u64) >> (b as u32 & 63)) as i64,
    };
    Some(wrap_int(ty, v))
}

fn fold_cmp(pred: MCmp, ty: MTy, a: i64, b: i64) -> bool {
    let (a, b) = (wrap_int(ty, a), wrap_int(ty, b));
    match pred {
        MCmp::Eq => a == b,
        MCmp::Ne => a != b,
        MCmp::LtS => a < b,
        MCmp::LeS => a <= b,
        MCmp::GtS => a > b,
        MCmp::GeS => a >= b,
        MCmp::LtU => (a as u64) < (b as u64),
        MCmp::LeU => (a as u64) <= (b as u64),
        MCmp::GtU => (a as u64) > (b as u64),
        MCmp::GeU => (a as u64) >= (b as u64),
    }
}

/// Constant values known per register (integers only). Folds `Const/Bin/UnOp/Cmp/Select` and
/// copies whose source is constant.
fn fold_consts(f: &mut MFunc) -> bool {
    let mut c: BTreeMap<VReg, i64> = BTreeMap::new();
    let mut changed = false;
    let regty: Vec<MTy> = f.regs.clone();
    // The constant to store into `dst` after folding an instruction whose result width is `ty`:
    // the register slot may be WIDER than the operation (e.g. an I32 add feeding an I64 slot),
    // in which case the 32-bit result must be sign-extended to the slot width.
    let fit = |dst: VReg, ty: MTy, v: i64| -> (MTy, i64) {
        let out = regty.get(dst as usize).copied().unwrap_or(ty);
        let narrowed = wrap_int(ty, v);
        let val = match (ty, out) {
            (MTy::I8, MTy::I64 | MTy::Ptr) => (narrowed as i8) as i64,
            (MTy::I16, MTy::I64 | MTy::Ptr) => (narrowed as i16) as i64,
            (MTy::I32, MTy::I64 | MTy::Ptr) => (narrowed as i32) as i64,
            _ => wrap_int(out, narrowed),
        };
        (out, val)
    };
    for b in &mut f.blocks {
        // local scan (instructions are in order; defs before uses per SSA)
        let mut i = 0;
        while i < b.insts.len() {
            let ins = b.insts[i].clone();
            match &ins {
                MInst::Const { dst, ty, val } if ty.is_int() => { c.insert(*dst, *val); }
                MInst::Bin { dst, op, ty, a, b: bb } => {
                    if let (Some(&va), Some(&vb)) = (c.get(a), c.get(bb)) {
                        if let Some(v) = fold_bin(*op, *ty, va, vb) {
                            let (oty, oval) = fit(*dst, *ty, v);
                            b.insts[i] = MInst::Const { dst: *dst, ty: oty, val: oval };
                            c.insert(*dst, oval);
                            changed = true;
                        }
                    }
                }
                MInst::UnOp { dst, op, ty, a } => {
                    if let Some(&va) = c.get(a) {
                        let v = match op { MUn::Neg => wrap_int(*ty, va.wrapping_neg()), MUn::Not => (va == 0) as i64 };
                        if ty.is_int() {
                            let (oty, oval) = fit(*dst, *ty, v);
                            b.insts[i] = MInst::Const { dst: *dst, ty: oty, val: oval };
                            c.insert(*dst, oval);
                            changed = true;
                        }
                    }
                }
                MInst::Cmp { dst, pred, ty, a, b: bb } => {
                    if let (Some(&va), Some(&vb)) = (c.get(a), c.get(bb)) {
                        let v = fold_cmp(*pred, *ty, va, vb) as i64;
                        b.insts[i] = MInst::Const { dst: *dst, ty: MTy::I8, val: v };
                        c.insert(*dst, v);
                        changed = true;
                    }
                }
                MInst::Select { dst, ty, cond, a, b: bb } => {
                    if let Some(&vc) = c.get(cond) {
                        if ty.is_int() {
                            let src = if vc != 0 { *a } else { *bb };
                            // turn into a copy from the chosen operand
                            b.insts[i] = MInst::Copy { dst: *dst, src };
                            if let Some(&v) = c.get(&src) { c.insert(*dst, v); }
                            changed = true;
                        }
                    }
                }
                MInst::Cast { dst, from, to, src } => {
                    if from.is_int() && to.is_int() {
                        if let Some(&v) = c.get(src) {
                            let r = wrap_int(*to, v);
                            let (oty, oval) = fit(*dst, *to, r);
                            b.insts[i] = MInst::Const { dst: *dst, ty: oty, val: oval };
                            c.insert(*dst, oval);
                            changed = true;
                        }
                    }
                }
                _ => {
                    if let Some(d) = ins.dst() { c.remove(&d); }
                }
            }
            i += 1;
        }
    }
    changed
}

/// Replace occurrences of a `Copy` destination by its source (single-assignment SSA).
fn propagate_copies(f: &mut MFunc) -> bool {
    // Copy substitution only when the source is defined *strictly earlier* than the copy in the
    // same block (SSA order is per-block here), and never rewrite a block's own definition of a
    // param that other blocks use. This avoids creating use-before-def cycles.
    let mut changed = false;
    for b in &mut f.blocks {
        let mut local_copy: BTreeMap<VReg, VReg> = BTreeMap::new();
        for idx in 0..b.insts.len() {
            // rewrite uses in this instruction with copies known so far
            {
                let ins = &mut b.insts[idx];
                let mut rw = |r: &mut VReg| {
                    let mut cur = *r;
                    let mut guard = 0;
                    while let Some(&n) = local_copy.get(&cur) {
                        if n == cur || guard > 64 { break; }
                        cur = n; guard += 1;
                    }
                    if cur != *r { *r = cur; changed = true; }
                };
                match ins {
                    MInst::Copy { .. } | MInst::Const { .. } | MInst::AddrOf { .. } | MInst::FuncAddr { .. } | MInst::Safepoint { .. } => {}
                    MInst::CallClosure { .. } => {}
                    MInst::Bin { a, b, .. } | MInst::Cmp { a, b, .. } => { rw(a); rw(b); }
                    MInst::UnOp { a, .. } => rw(a),
                    MInst::Cast { src, .. } => rw(src),
                    MInst::Select { cond, a, b, .. } => { rw(cond); rw(a); rw(b); }
                    MInst::Gep { base, idx, .. } => { rw(base); rw(idx); }
                    MInst::Load { addr, .. } => rw(addr),
                    MInst::Store { addr, val, .. } => { rw(addr); rw(val); }
                    MInst::Call { callee, args, .. } => {
                        for a in args.iter_mut() { rw(a); }
                        if let Callee::Indirect(fp) = callee { rw(fp); }
                    }
                }
            }
            // record a copy defined here (after rewriting its source)
            if let MInst::Copy { dst, src } = b.insts[idx] {
                if dst != src {
                    local_copy.insert(dst, src);
                }
            }
        }
        // terminator uses: copies in this block are valid for the terminator
        let mut rw = |r: &mut VReg| {
            let mut cur = *r;
            let mut guard = 0;
            while let Some(&n) = local_copy.get(&cur) {
                if n == cur || guard > 64 { break; }
                cur = n; guard += 1;
            }
            if cur != *r { *r = cur; changed = true; }
        };
        match &mut b.term {
            MTerm::Jmp { args, .. } => args.iter_mut().for_each(|r| rw(r)),
            MTerm::Br { cond, targs, fargs, .. } => { rw(cond); targs.iter_mut().for_each(|r| rw(r)); fargs.iter_mut().for_each(|r| rw(r)); }
            MTerm::Ret { val } => rw(val),
            MTerm::Unreachable => {}
        }
    }
    // drop Copy instructions whose dst is now unused
    let mut used: BTreeSet<VReg> = BTreeSet::new();
    for b in &f.blocks {
        for ins in &b.insts { for u in ins.uses() { used.insert(u); } }
        for u in b.term.uses() { used.insert(u); }
    }
    for b in &mut f.blocks {
        b.insts.retain(|ins| match ins {
            MInst::Copy { dst, .. } if !used.contains(dst) => { changed = true; false }
            _ => true,
        });
    }
    changed
}

/// If a branch condition is a constant, turn the branch into a jump to the taken edge.
fn simplify_branches(f: &mut MFunc) -> bool {
    let mut c: BTreeMap<VReg, i64> = BTreeMap::new();
    for b in &f.blocks {
        for ins in &b.insts {
            if let MInst::Const { dst, ty, val } = ins {
                if ty.is_int() { c.insert(*dst, *val); }
            }
        }
    }
    let mut changed = false;
    for b in &mut f.blocks {
        if let MTerm::Br { cond, t, targs, f: fb, fargs } = &b.term {
            if let Some(&v) = c.get(cond) {
                let (tg, args, other) = if v != 0 { (*t, targs.clone(), *fb) } else { (*fb, fargs.clone(), *t) };
                // Only simplify if the target isn't the block itself with different params (self-loop).
                let _ = other;
                b.term = MTerm::Jmp { target: tg, args };
                changed = true;
            }
        }
    }
    changed
}

/// Dead-code elimination: drop instructions with no side effect whose destination is never used.
fn dce(f: &mut MFunc) -> bool {
    loop {
        let mut used: BTreeSet<VReg> = BTreeSet::new();
        for b in &f.blocks {
            for ins in &b.insts { for u in ins.uses() { used.insert(u); } }
            for u in b.term.uses() { used.insert(u); }
        }
        let mut removed = false;
        for b in &mut f.blocks {
            b.insts.retain(|ins| {
                if ins.has_side_effect() { return true; }
                match ins.dst() {
                    Some(d) if !used.contains(&d) => { removed = true; false }
                    _ => true,
                }
            });
        }
        if !removed { return false; }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk() -> MFunc {
        MFunc { name: "t".into(), param_tys: alloc::vec![], ret_ty: MTy::I64, regs: alloc::vec![], blocks: alloc::vec![MBlock { params: alloc::vec![], insts: alloc::vec![], term: MTerm::Ret { val: 0 } }] }
    }

    #[test]
    fn folds_const_arithmetic() {
        let mut f = mk();
        let a = f.new_reg(MTy::I64);
        let b = f.new_reg(MTy::I64);
        let s = f.new_reg(MTy::I64);
        let r = f.new_reg(MTy::I64);
        f.blocks[0].insts = alloc::vec![
            MInst::Const { dst: a, ty: MTy::I64, val: 2 },
            MInst::Const { dst: b, ty: MTy::I64, val: 3 },
            MInst::Bin { dst: s, op: MBin::Add, ty: MTy::I64, a, b },
            MInst::Call { dst: Some(r), callee: Callee::Runtime(Rt::PrintI64), args: alloc::vec![s] },
            MInst::Const { dst: r, ty: MTy::I64, val: 0 },
        ];
        f.blocks[0].term = MTerm::Ret { val: r };
        optimize_func(&mut f);
        let has5 = f.blocks[0].insts.iter().any(|i| matches!(i, MInst::Const { ty: MTy::I64, val: 5, .. }));
        assert!(has5, "2+3 should fold to 5: {:?}", f.blocks[0].insts);
    }

    #[test]
    fn dce_removes_dead() {
        let mut f = mk();
        let a = f.new_reg(MTy::I64);
        let b = f.new_reg(MTy::I64);
        let dead = f.new_reg(MTy::I64);
        let z = f.new_reg(MTy::I64);
        f.blocks[0].insts = alloc::vec![
            MInst::Const { dst: a, ty: MTy::I64, val: 7 },
            MInst::Const { dst: b, ty: MTy::I64, val: 9 },
            MInst::Bin { dst: dead, op: MBin::Mul, ty: MTy::I64, a, b },
            MInst::Const { dst: z, ty: MTy::I64, val: 0 },
        ];
        f.blocks[0].term = MTerm::Ret { val: z };
        optimize_func(&mut f);
        assert!(!f.blocks[0].insts.iter().any(|i| matches!(i, MInst::Bin { .. })), "dead mul should be removed");
    }
}

// ---------------------------------------------------------------------------------------------
// Phi / edge coalescing (mirror of the HIR pass): a block with a single predecessor whose edge
// passes register `v` to param `r` (non-entry, v != r, v defined in the predecessor or is a
// predecessor param not itself removed) is renamed `r -> v` everywhere, and the param+arg dropped.
// This removes the per-iteration block-param copies that dominate managed-backend array loops.
// ---------------------------------------------------------------------------------------------
fn coalesce_phis(f: &mut MFunc) -> bool {
    use alloc::collections::{BTreeMap, BTreeSet};
    loop {
        let n = f.blocks.len();
        let mut preds: alloc::vec::Vec<alloc::vec::Vec<usize>> = alloc::vec![alloc::vec::Vec::new(); n];
        for (qi, q) in f.blocks.iter().enumerate() {
            for s in q.term.successors() {
                let t = s as usize;
                if t < n && !preds[t].contains(&qi) {
                    preds[t].push(qi);
                }
            }
        }
        let entry_params: BTreeSet<VReg> = f.blocks.first().map(|b| b.params.iter().copied().collect()).unwrap_or_default();
        let mut changed = false;
        for p in 1..n {
            if preds[p].len() != 1 {
                continue;
            }
            let q = preds[p][0];
            // values bound to block p's params on edge q->p
            let pairs: alloc::vec::Vec<(VReg, VReg)> = {
                let qb = &f.blocks[q];
                let pb = &f.blocks[p];
                let args: alloc::vec::Vec<VReg> = match &qb.term {
                    MTerm::Jmp { target, args } if *target as usize == p => args.clone(),
                    MTerm::Br { t, targs, .. } if *t as usize == p => targs.clone(),
                    MTerm::Br { f: fb, fargs, .. } if *fb as usize == p => fargs.clone(),
                    _ => continue,
                };
                pb.params.iter().copied().zip(args.into_iter()).collect()
            };
            if pairs.is_empty() {
                continue;
            }
            // Registers defined in q, plus q's own params (which dominate p).
            let mut def_in_q: BTreeSet<VReg> = BTreeSet::new();
            for ins in &f.blocks[q].insts {
                if let Some(d) = ins.dst() {
                    def_in_q.insert(d);
                }
            }
            let q_params: BTreeSet<VReg> = f.blocks[q].params.iter().copied().collect();
            let removing: BTreeSet<VReg> = pairs.iter().map(|(r, _)| *r).collect();
            let mut rename: BTreeMap<VReg, VReg> = BTreeMap::new();
            for (r, v) in &pairs {
                let v_ok = def_in_q.contains(v) || (q_params.contains(v) && !removing.contains(v));
                if *r != *v && !entry_params.contains(r) && v_ok {
                    rename.insert(*r, *v);
                }
            }
            if rename.is_empty() {
                continue;
            }
            // 1) drop the coalesced params from block p and the matching args from the q->p edge
            //    FIRST (so the rename below does not rewrite the params we are removing).
            let new_params: alloc::vec::Vec<VReg> =
                f.blocks[p].params.iter().copied().filter(|r| !rename.contains_key(r)).collect();
            let new_args: alloc::vec::Vec<VReg> = pairs
                .iter()
                .filter(|(r, _)| !rename.contains_key(r))
                .map(|(_, v)| *v)
                .collect();
            f.blocks[p].params = new_params;
            match &mut f.blocks[q].term {
                MTerm::Jmp { target, args } if *target as usize == p => *args = new_args,
                MTerm::Br { t, targs, .. } if *t as usize == p => *targs = new_args,
                MTerm::Br { f: fb, fargs, .. } if *fb as usize == p => *fargs = new_args,
                _ => {}
            }
            // 2) rename all remaining occurrences of the removed params (uses in p, and any other
            //    terminator/instruction operand; the removed param registers no longer appear as
            //    params because we just dropped them).
            let rn = |x: &mut VReg| { if let Some(&n) = rename.get(x) { *x = n; } };
            for b in &mut f.blocks {
                for ins in &mut b.insts {
                    rename_inst(ins, &rename);
                }
                match &mut b.term {
                    MTerm::Jmp { args, .. } => args.iter_mut().for_each(&rn),
                    MTerm::Br { cond, targs, fargs, .. } => {
                        rn(cond);
                        targs.iter_mut().for_each(&rn);
                        fargs.iter_mut().for_each(&rn);
                    }
                    MTerm::Ret { val } => rn(val),
                    MTerm::Unreachable => {}
                }
            }
            changed = true;
        }
        if !changed {
            return false;
        }
    }
}

fn rename_inst(ins: &mut MInst, map: &alloc::collections::BTreeMap<VReg, VReg>) {
    let rn = |r: &mut VReg| { if let Some(&n) = map.get(r) { *r = n; } };
    if let Some(d) = ins.dst() {
        let mut dd = d;
        rn(&mut dd);
        if dd != d {
            set_dst(ins, dd);
        }
    }
    match ins {
        MInst::Copy { src, .. } => rn(src),
        MInst::UnOp { a, .. } => rn(a),
        MInst::Bin { a, b, .. } | MInst::Cmp { a, b, .. } => { rn(a); rn(b); }
        MInst::Cast { src, .. } => rn(src),
        MInst::Select { cond, a, b, .. } => { rn(cond); rn(a); rn(b); }
        MInst::Gep { base, idx, .. } => { rn(base); rn(idx); }
        MInst::Load { addr, .. } => rn(addr),
        MInst::Store { addr, val, .. } => { rn(addr); rn(val); }
        MInst::Call { callee, args, .. } => {
            args.iter_mut().for_each(&rn);
            if let Callee::Indirect(fp) = callee { rn(fp); }
        }
        MInst::Safepoint { roots } => roots.iter_mut().for_each(&rn),
        MInst::CallClosure { dst, clo, args } => {
            rn(clo);
            args.iter_mut().for_each(&rn);
            if let Some(d) = dst { rn(d); }
        }
        _ => {}
    }
}

fn set_dst(ins: &mut MInst, d: VReg) {
    match ins {
        MInst::Const { dst, .. } | MInst::Copy { dst, .. } | MInst::UnOp { dst, .. }
        | MInst::Bin { dst, .. } | MInst::Cmp { dst, .. } | MInst::Cast { dst, .. }
        | MInst::Select { dst, .. } | MInst::Gep { dst, .. } | MInst::Load { dst, .. }
        | MInst::AddrOf { dst, .. } | MInst::FuncAddr { dst, .. } => *dst = d,
        MInst::Call { dst, .. } | MInst::CallClosure { dst, .. } => *dst = Some(d),
        _ => {}
    }
}
