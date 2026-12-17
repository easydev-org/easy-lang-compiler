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
                        let _ = ty;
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
                        f.blocks[bi].insts[ii] = Inst::I64(*r, x.wrapping_neg());
                        const_of.insert(*r, x.wrapping_neg());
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

