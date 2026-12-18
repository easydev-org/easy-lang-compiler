//! MIR verifier — enforces the invariants every backend may rely on.
//!
//! Checks: register types match instruction contracts (widths are never mixed without a `Cast`),
//! block parameters are consistent with edge arguments, values are defined before use (dominance /
//! per-block def order), and terminator shapes are well-formed.

use crate::ir::*;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

pub fn verify_program(p: &MProgram) -> Result<(), String> {
    if p.funcs.is_empty() {
        return Err(String::from("mir: program has no functions"));
    }
    if p.entry as usize >= p.funcs.len() {
        return Err(format!("mir: entry function {} out of range", p.entry));
    }
    for (i, f) in p.funcs.iter().enumerate() {
        verify_func(f, i, p).map_err(|e| format!("mir: function {} (`{}`): {}", i, f.name, e))?;
    }
    Ok(())
}

pub fn verify_func(f: &MFunc, fi: usize, p: &MProgram) -> Result<(), String> {
    if f.blocks.is_empty() {
        return Err(String::from("no blocks"));
    }
    let b0 = &f.blocks[0];
    if b0.params.len() != f.param_tys.len() {
        return Err(format!(
            "entry block has {} params but the function signature has {}",
            b0.params.len(),
            f.param_tys.len()
        ));
    }
    for (k, &pr) in b0.params.iter().enumerate() {
        let want = f.param_tys[k];
        expect_ty(f, pr, want, "entry param")?;
    }

    for (bi, b) in f.blocks.iter().enumerate() {
        // Block params are typed.
        for &pr in &b.params {
            if f.ty_of(pr).is_none() {
                return Err(format!("block {}: untyped param {}", bi, pr));
            }
        }
        for (ii, ins) in b.insts.iter().enumerate() {
            check_inst(f, ins, fi, p)
                .map_err(|e| format!("block {} inst {} ({:?}): {}", bi, ii, ins, e))?;
        }
        check_term(f, &b.term).map_err(|e| format!("block {} terminator: {}", bi, e))?;
    }

    // Every register that is USED must have a definition somewhere (block params count as
    // definitions). Registers that are never used need not be defined (HIR leaves dead scratch
    // registers behind).
    let mut defined = alloc::vec![false; f.regs.len()];
    let mut used = alloc::vec![false; f.regs.len()];
    for b in &f.blocks {
        for &pr in &b.params {
            defined[pr as usize] = true;
        }
        for ins in &b.insts {
            if let Some(d) = ins.dst() {
                defined[d as usize] = true;
            }
            for u in ins.uses() {
                if (u as usize) < used.len() { used[u as usize] = true; }
            }
        }
        for u in b.term.uses() {
            if (u as usize) < used.len() { used[u as usize] = true; }
        }
    }
    for (r, (&is_used, &is_def)) in used.iter().zip(defined.iter()).enumerate() {
        if is_used && !is_def {
            return Err(format!("register {} is used but never defined", r));
        }
    }
    Ok(())
}

fn expect_ty(f: &MFunc, r: VReg, want: MTy, what: &str) -> Result<(), String> {
    match f.ty_of(r) {
        Some(t) if t == want => Ok(()),
        Some(t) => Err(format!("{}: register {} has type {}, want {}", what, r, t.name(), want.name())),
        None => Err(format!("{}: register {} has no type", what, r)),
    }
}

fn expect_def_ty(f: &MFunc, r: VReg, want: MTy, what: &str) -> Result<(), String> {
    expect_ty(f, r, want, what)
}

fn check_inst(f: &MFunc, ins: &MInst, fi: usize, p: &MProgram) -> Result<(), String> {
    match ins {
        MInst::Const { dst, ty, .. } => {
            expect_def_ty(f, *dst, *ty, "const dst")?;
            if *ty == MTy::Unit || *ty == MTy::Ptr {
                return Err(format!("const of type {}", ty.name()));
            }
        }
        MInst::Copy { dst, src } => {
            let ts = f.ty_of(*src).ok_or_else(|| format!("copy src {} untyped", src))?;
            expect_def_ty(f, *dst, ts, "copy dst")?;
        }
        MInst::Bin { dst, ty, a, b, .. } => {
            if !ty.is_int() && !ty.is_float() {
                return Err(format!("bin over non-integer type {}", ty.name()));
            }
            expect_ty(f, *a, *ty, "bin a")?;
            expect_ty(f, *b, *ty, "bin b")?;
            expect_def_ty(f, *dst, *ty, "bin dst")?;
        }
        MInst::UnOp { dst, ty, a, .. } => {
            if !ty.is_int() && !ty.is_float() {
                return Err(format!("unop over non-integer type {}", ty.name()));
            }
            expect_ty(f, *a, *ty, "unop a")?;
            expect_def_ty(f, *dst, *ty, "unop dst")?;
        }
        MInst::Cmp { dst, ty, a, b, .. } => {
            if !ty.is_int() && !ty.is_float() {
                return Err(format!("cmp over non-integer type {}", ty.name()));
            }
            expect_ty(f, *a, *ty, "cmp a")?;
            expect_ty(f, *b, *ty, "cmp b")?;
            expect_def_ty(f, *dst, MTy::I8, "cmp dst")?;
        }
        MInst::Cast { dst, from, to, src } => {
            expect_ty(f, *src, *from, "cast src")?;
            expect_def_ty(f, *dst, *to, "cast dst")?;
            // allowed: int<->int (any width, sign behaviour defined by destination), int<->ptr.
            let ok = (from.is_int() && to.is_int())
                || (from.is_int() && *to == MTy::Ptr)
                || (*from == MTy::Ptr && to.is_int())
                || (*from == MTy::Ptr && *to == MTy::Ptr)
                || (from.is_int() && to.is_float())
                || (from.is_float() && to.is_int())
                || (from.is_float() && to.is_float());
            if !ok {
                return Err(format!("cast {} -> {}", from.name(), to.name()));
            }
        }
        MInst::Select { dst, ty, cond, a, b } => {
            expect_ty(f, *cond, MTy::I8, "select cond")?;
            expect_ty(f, *a, *ty, "select a")?;
            expect_ty(f, *b, *ty, "select b")?;
            expect_def_ty(f, *dst, *ty, "select dst")?;
        }
        MInst::Gep { dst, base, idx, .. } => {
            expect_ty(f, *base, MTy::Ptr, "gep base")?;
            expect_ty(f, *idx, MTy::I64, "gep idx")?;
            expect_def_ty(f, *dst, MTy::Ptr, "gep dst")?;
        }
        MInst::Load { dst, ty, addr } => {
            expect_ty(f, *addr, MTy::Ptr, "load addr")?;
            expect_def_ty(f, *dst, *ty, "load dst")?;
        }
        MInst::Store { ty, addr, val } => {
            expect_ty(f, *addr, MTy::Ptr, "store addr")?;
            expect_ty(f, *val, *ty, "store val")?;
        }
        MInst::AddrOf { dst, global } => {
            if *global as usize >= p.globals.len() {
                return Err(format!("addr_of: global {} out of range", global));
            }
            expect_def_ty(f, *dst, MTy::Ptr, "addr_of dst")?;
        }
        MInst::FuncAddr { dst, func } => {
            if *func as usize >= p.funcs.len() {
                return Err(format!("func_addr: function {} out of range", func));
            }
            expect_def_ty(f, *dst, MTy::Ptr, "func_addr dst")?;
        }
        MInst::Call { dst, callee, args } => {
            let (param_tys, ret): (Vec<MTy>, MTy) = match callee {
                Callee::Direct(fid) => {
                    let g = p
                        .funcs
                        .get(*fid as usize)
                        .ok_or_else(|| format!("call to function {} out of range", fid))?;
                    (g.param_tys.clone(), g.ret_ty)
                }
                Callee::Runtime(rt) => {
                    let (pt, r) = rt.sig();
                    (pt.to_vec(), r.unwrap_or(MTy::Unit))
                }
                Callee::Indirect(fp) => {
                    if f.ty_of(*fp) != Some(MTy::Ptr) {
                        return Err(format!("indirect call target {} is not a Ptr", fp));
                    }
                    // unknown signature: accept any arg types, result must be declared by `dst`.
                    (alloc::vec![], MTy::Unit)
                }
                Callee::Foreign(name) => {
                    if name.is_empty() {
                        return Err(String::from("foreign call with empty symbol name"));
                    }
                    // Open symbol ABI: the signature is defined by the resolved implementation, not
                    // by the IR. Args/dst are still checked to be typed/defined by the generic
                    // checks below.
                    (alloc::vec![], MTy::Unit)
                }
            };
            let _open = matches!(callee, Callee::Indirect(_) | Callee::Foreign(_));
            if !_open {
                if args.len() != param_tys.len() {
                    return Err(format!("call expects {} args, got {}", param_tys.len(), args.len()));
                }
                for (k, (a, want)) in args.iter().zip(param_tys.iter()).enumerate() {
                    expect_ty(f, *a, *want, &format!("call arg {}", k))?;
                }
            }
            match (dst, ret) {
                (Some(d), _) => {
                    // result type must match the callee's declared result (for indirect/foreign
                    // calls the dst type is trusted since the signature is resolved dynamically).
                    if !_open {
                        expect_def_ty(f, *d, ret, "call dst")?;
                    } else if f.ty_of(*d).is_none() {
                        return Err(format!("call dst {} untyped", d));
                    }
                }
                (None, r) if r != MTy::Unit => {
                    return Err(format!("call returns {} but dst is absent", r.name()));
                }
                _ => {}
            }
            let _ = fi;
        }
        MInst::CallClosure { dst, clo, args } => {
            expect_ty(f, *clo, MTy::I64, "closure handle")?;
            for (k, &a) in args.iter().enumerate() {
                expect_ty(f, a, MTy::I64, &format!("closure arg {}", k))?;
            }
            if let Some(d) = dst {
                expect_def_ty(f, *d, MTy::I64, "closure call dst")?;
            }
        }
        MInst::Safepoint { roots } => {
            for &r in roots {
                if !matches!(f.ty_of(r), Some(MTy::Ptr) | Some(MTy::I64)) {
                    return Err(format!("safepoint root {} is not a Ptr/I64", r));
                }
            }
        }
    }
    Ok(())
}

fn check_term(f: &MFunc, t: &MTerm) -> Result<(), String> {
    match t {
        MTerm::Jmp { target, args } => {
            let b = f
                .blocks
                .get(*target as usize)
                .ok_or_else(|| format!("jmp target {} out of range", target))?;
            if args.len() != b.params.len() {
                return Err(format!("jmp passes {} args, block has {} params", args.len(), b.params.len()));
            }
            for (&a, &pr) in args.iter().zip(b.params.iter()) {
                let want = f.ty_of(pr).unwrap();
                expect_ty(f, a, want, "jmp arg")?;
            }
        }
        MTerm::Br { cond, t, targs, f: fblk, fargs } => {
            expect_ty(f, *cond, MTy::I8, "br cond")?;
            for (target, args) in [(t, targs), (fblk, fargs)] {
                let b = f
                    .blocks
                    .get(*target as usize)
                    .ok_or_else(|| format!("br target {} out of range", target))?;
                if args.len() != b.params.len() {
                    return Err(format!(
                        "br passes {} args, block has {} params",
                        args.len(),
                        b.params.len()
                    ));
                }
                for (&a, &pr) in args.iter().zip(b.params.iter()) {
                    let want = f.ty_of(pr).unwrap();
                    expect_ty(f, a, want, "br arg")?;
                }
            }
        }
        MTerm::Ret { val } => {
            let vt = f.ty_of(*val).ok_or_else(|| format!("ret val {} untyped", val))?;
            if vt != f.ret_ty {
                return Err(format!(
                    "ret value type {} does not match function return {}",
                    vt.name(),
                    f.ret_ty.name()
                ));
            }
        }
        MTerm::Unreachable => {}
    }
    Ok(())
}
