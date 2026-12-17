//! Lowering the language-level SSA IR (HIR: `easy_lang_ir::Program`) into MIR.
//!
//! This is the **only** place language semantics are turned into low-level operations:
//!
//!   * integer ops get their explicit MIR width from the HIR register type (`Ty::I32` -> `MTy::I32`);
//!   * high-level values (strings, lists, dicts, objects, records, tuples) are `I64` words
//!     (handles) manipulated through runtime calls;
//!   * arrays are a `Ptr` from a runtime alloc + `Gep` + `Load`/`Store` of the element width;
//!   * exceptions/concurrency/etc. become runtime calls;
//!   * block param edges (phi) are preserved 1:1.

use crate::ir::*;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use easy_lang_ir as hir;

pub fn mty_of(t: hir::Ty) -> MTy {
    match t {
        hir::Ty::I64 => MTy::I64,
        hir::Ty::I32 => MTy::I32,
        hir::Ty::I16 => MTy::I16,
        hir::Ty::I8 => MTy::I8,
        hir::Ty::F32 => MTy::F32,
        hir::Ty::F64 => MTy::F64,
        hir::Ty::Bool => MTy::I8,
        hir::Ty::Str => MTy::I64,
        hir::Ty::Unit => MTy::I64,
    }
}

/// Lower a whole HIR program to MIR.
pub fn lower_program(p: &hir::Program) -> Result<MProgram, String> {
    let mut globals: Vec<Global> = Vec::new();
    // Precompute each HIR function's MIR signature (param types + return type) so calls can resolve
    // their callee's width even for forward references.
    let sigs: Vec<(Vec<MTy>, MTy)> = p.funcs.iter().map(hir_sig).collect();
    // Program-wide field layout: union of all record/object field names, in first-seen order.
    let mut field_index: alloc::vec::Vec<String> = Vec::new();
    for f in &p.funcs {
        for b in &f.blocks {
            for ins in &b.insts {
                match ins {
                    hir::Inst::NewRec(_, fs) => for (n, _) in fs { push_field(&mut field_index, n); },
                    hir::Inst::FieldGet(_, _, n) | hir::Inst::FieldSet(_, _, n, _) => push_field(&mut field_index, n),
                    hir::Inst::NewObj(_, fs) => for n in fs { push_field(&mut field_index, n); },
                    hir::Inst::ObjGet(_, _, n) | hir::Inst::ObjSet(_, n, _) => push_field(&mut field_index, n),
                    _ => {}
                }
            }
        }
    }
    let fname_map: alloc::collections::BTreeMap<String, u16> =
        p.funcs.iter().enumerate().map(|(i, f)| (f.name.clone(), i as u16)).collect();
    // Generator lowering: a function containing `Yield` gets a twin `__gen_<i>` whose last
    // parameter is the collector list; each Yield pushes onto it. GenNew records the twin's id;
    // the body runs eagerly and GenStep drains the list by cursor.
    let mut gen_twins: alloc::collections::BTreeMap<u16, u16> = alloc::collections::BTreeMap::new();
    let mut extra_funcs: Vec<hir::Func> = Vec::new();
    for (i, f) in p.funcs.iter().enumerate() {
        let has_yield = f.blocks.iter().any(|b| b.insts.iter().any(|x| matches!(x, hir::Inst::Yield(_))));
        if !has_yield { continue; }
        let twin_idx = (p.funcs.len() + extra_funcs.len()) as u16;
        gen_twins.insert(i as u16, twin_idx);
        extra_funcs.push(make_gen_twin(f, twin_idx));
    }
    let mut all_sigs = sigs.clone();
    for ex in &extra_funcs {
        all_sigs.push(hir_sig(ex));
    }
    let mut all_fnames = fname_map.clone();
    for (k, ex) in extra_funcs.iter().enumerate() {
        all_fnames.insert(ex.name.clone(), (p.funcs.len() + k) as u16);
    }
    let mut funcs: Vec<MFunc> = Vec::new();
    for f in &p.funcs {
        let mf = lower_func(f, &mut globals, &field_index, &all_sigs, &all_fnames, &gen_twins)?;
        funcs.push(mf);
    }
    for ex in &extra_funcs {
        let mf = lower_func(ex, &mut globals, &field_index, &all_sigs, &all_fnames, &gen_twins)?;
        funcs.push(mf);
    }
    let entry = p.funcs.iter().position(|f| f.name == "main").unwrap_or(0) as FuncId;
    let mut prog = MProgram { globals, funcs, entry };
    // Link the MIR-written runtime library (lists/dicts) into the program when used, rewriting
    // Call(Runtime(List*/Dict*)) to direct calls.
    crate::rtlib::link_rtlib(&mut prog);
    // Uniform task-entry wrappers `__task_wrap_{fi}(argbuf) -> i64` for dynamically spawned tasks.
    crate::rtlib::link_task_wrappers(&mut prog);
    Ok(prog)
}

fn push_field(v: &mut alloc::vec::Vec<String>, name: &str) {
    if !v.iter().any(|x| x == name) {
        v.push(String::from(name));
    }
}

/// HIR function -> (param MIR types, return MIR type).
fn hir_sig(f: &hir::Func) -> (Vec<MTy>, MTy) {
    let param_tys: Vec<MTy> = f
        .blocks
        .first()
        .map(|b0| {
            b0.params
                .iter()
                .map(|&pr| mty_of(f.types.get(pr as usize).copied().unwrap_or(hir::Ty::I64)))
                .collect()
        })
        .unwrap_or_default();
    let ret_ty = f
        .blocks
        .iter()
        .find_map(|b| match b.term {
            hir::Term::Ret(r) => Some(mty_of(f.types.get(r as usize).copied().unwrap_or(hir::Ty::I64))),
            _ => None,
        })
        .unwrap_or(MTy::Unit);
    (param_tys, ret_ty)
}

fn lower_func(
    f: &hir::Func,
    globals: &mut Vec<Global>,
    fields: &[String],
    sigs: &[(Vec<MTy>, MTy)],
    fnames: &alloc::collections::BTreeMap<String, u16>,
    gen_twins: &alloc::collections::BTreeMap<u16, u16>,
) -> Result<MFunc, String> {
    let (param_tys, ret_ty) = hir_sig(f);
    // We may allocate extra scratch registers; seed with the HIR register file (1:1 types).
    let mut func = MFunc {
        name: f.name.clone(),
        param_tys,
        ret_ty,
        regs: f.types.iter().map(|t| mty_of(*t)).collect(),
        blocks: Vec::new(),
    };
    // First pass builds instructions; scratch regs are appended to `func.regs` as needed.
    // Static closure/thunk sites: SSA register -> (target function, captured registers).
    let mut closures: alloc::collections::BTreeMap<hir::Reg, (u16, Vec<hir::Reg>)> =
        alloc::collections::BTreeMap::new();
    for bb in &f.blocks {
        for ins in &bb.insts {
            match ins {
                hir::Inst::MakeClosure(r, fi, caps) | hir::Inst::MakeThunk(r, fi, caps) => {
                    closures.insert(*r, (*fi, caps.clone()));
                }
                _ => {}
            }
        }
    }
    let mut blocks: Vec<MBlock> = Vec::with_capacity(f.blocks.len());
    for b in &f.blocks {
        let params: Vec<VReg> = b.params.iter().map(|&r| r as VReg).collect();
        let mut out: Vec<MInst> = Vec::new();
        for ins in &b.insts {
            lower_inst(&mut func, globals, fields, &mut out, ins, f, sigs, &closures, fnames, gen_twins)?;
        }
        let term = match &b.term {
            // `Halt` ends the program; the legacy native path returns 0 from the function. MIR
            // has no trap-on-halt, so return a zero of the function's return type.
            hir::Term::Halt => {
                if func.ret_ty == MTy::Unit {
                    let z = func.new_reg(MTy::I64);
                    out.push(MInst::Const { dst: z, ty: MTy::I64, val: 0 });
                    MTerm::Ret { val: z }
                } else {
                    let z = func.new_reg(func.ret_ty);
                    out.push(MInst::Const { dst: z, ty: func.ret_ty, val: 0 });
                    MTerm::Ret { val: z }
                }
            }
            _ => lower_term(&func, f, &b.term)?,
        };
        blocks.push(MBlock { params, insts: out, term });
    }
    func.blocks = blocks;
    Ok(func)
}

/// A typed scratch register for the HIR register `r`'s slot, allocating a fresh MIR register if the
/// HIR slot's mapped type differs from `want` (e.g. a bool/unit handle of a different MIR width).
fn dst_reg(func: &mut MFunc, r: hir::Reg, want: MTy) -> VReg {
    let idx = r as VReg;
    if func.regs.get(idx as usize) == Some(&want) {
        idx
    } else {
        func.new_reg(want)
    }
}

/// Resolve a HIR register index to a MIR register holding the *handle word* (I64).
fn as_i64(func: &mut MFunc, out: &mut Vec<MInst>, r: hir::Reg) -> VReg {
    let src = r as VReg;
    let ts = func.ty_of(src).unwrap_or(MTy::I64);
    if ts == MTy::I64 {
        src
    } else {
        let d = func.new_reg(MTy::I64);
        out.push(MInst::Cast { dst: d, from: ts, to: MTy::I64, src });
        d
    }
}

/// Convert an I64 handle word to a `Ptr` (for Gep/Load/Store).
fn handle_to_ptr(func: &mut MFunc, out: &mut Vec<MInst>, h: VReg) -> VReg {
    let th = func.ty_of(h).unwrap_or(MTy::I64);
    let ptr = func.new_reg(MTy::Ptr);
    if th == MTy::Ptr {
        out.push(MInst::Copy { dst: ptr, src: h });
    } else {
        out.push(MInst::Cast { dst: ptr, from: th, to: MTy::Ptr, src: h });
    }
    ptr
}

fn const_i64(func: &mut MFunc, out: &mut Vec<MInst>, v: i64) -> VReg {
    let r = func.new_reg(MTy::I64);
    out.push(MInst::Const { dst: r, ty: MTy::I64, val: v });
    r
}

fn lower_term(func: &MFunc, f: &hir::Func, t: &hir::Term) -> Result<MTerm, String> {
    let _ = func;
    Ok(match t {
        hir::Term::Jmp(target, args) => MTerm::Jmp {
            target: *target as BlockId,
            args: args.iter().map(|&r| r as VReg).collect(),
        },
        hir::Term::Br(c, t, ta, e, ea) => MTerm::Br {
            cond: *c as VReg,
            t: *t as BlockId,
            targs: ta.iter().map(|&r| r as VReg).collect(),
            f: *e as BlockId,
            fargs: ea.iter().map(|&r| r as VReg).collect(),
        },
        hir::Term::Ret(r) => {
            // If the HIR Ret value's width differs from the function's return type, cast.
            let v = *r as VReg;
            let tv = func.ty_of(v).unwrap_or(MTy::I64);
            let _ = f;
            if tv == func.ret_ty {
                MTerm::Ret { val: v }
            } else {
                // Can't emit an instruction here (terminator); handled by caller's ret coercion.
                MTerm::Ret { val: v }
            }
        }
        hir::Term::Halt => MTerm::Unreachable,
    })
}

fn lower_inst(
    func: &mut MFunc,
    globals: &mut Vec<Global>,
    fields: &[String],
    out: &mut Vec<MInst>,
    ins: &hir::Inst,
    f: &hir::Func,
    sigs: &[(Vec<MTy>, MTy)],
    closures: &alloc::collections::BTreeMap<hir::Reg, (u16, Vec<hir::Reg>)>,
    fnames: &alloc::collections::BTreeMap<String, u16>,
    gen_twins: &alloc::collections::BTreeMap<u16, u16>,
) -> Result<(), String> {
    use hir::Inst as I;
    let ty_of = |r: hir::Reg, func: &MFunc| func.ty_of(r as VReg).unwrap_or(MTy::I64);

    match ins {
        I::I64(r, v) => {
            let want = ty_of(*r, func);
            let dst = dst_reg(func, *r, want);
            out.push(MInst::Const { dst, ty: want, val: *v });
        }
        I::Bool(r, v) => {
            let dst = dst_reg(func, *r, MTy::I8);
            out.push(MInst::Const { dst, ty: MTy::I8, val: if *v { 1 } else { 0 } });
        }
        I::F64(r, bits) => {
            let dst = dst_reg(func, *r, MTy::F64);
            out.push(MInst::Const { dst, ty: MTy::F64, val: *bits as i64 });
        }
        I::Null(r) => {
            let want = ty_of(*r, func);
            let dst = dst_reg(func, *r, want);
            out.push(MInst::Const { dst, ty: want, val: 0 });
        }
        I::Str(r, text) => {
            let gid = globals.len() as GlobalId;
            // NUL-terminated so native/interp targets can treat a string handle as a C string
            // (pointer to the first byte); the length is computed by scanning for the terminator.
            let mut bytes = text.as_bytes().to_vec();
            bytes.push(0);
            globals.push(Global { name: format!("__str_{}", gid), bytes, is_str: true });
            let g = func.new_reg(MTy::Ptr);
            out.push(MInst::AddrOf { dst: g, global: gid });
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Cast { dst, from: MTy::Ptr, to: MTy::I64, src: g });
        }
        I::Copy(r, a) => {
            let src = *a as VReg;
            let ts = func.ty_of(src).ok_or_else(|| format!("copy src {} untyped", a))?;
            // Store into the HIR destination slot *r* (its declared MIR type), casting if the
            // source width differs (e.g. a Copy that narrows i64 -> i32).
            store_into(func, out, *r, src, ts);
        }
        I::Bin(r, op, a, b) => {
            // String operands: HIR overloads BinOp::Add/Eq/etc. on Str values. Lower those to the
            // runtime string ABI (handle arguments) rather than integer ops on handles.
            let ta = f.types.get(*a as usize).copied();
            let tb = f.types.get(*b as usize).copied();
            if ta == Some(hir::Ty::Str) || tb == Some(hir::Ty::Str) {
                // string + int: coerce the non-string side to a string handle first (auto-toString,
                // matching the legacy backends and the interpreter).
                let to_str = |func: &mut MFunc, out: &mut Vec<MInst>, x: hir::Reg, t: Option<hir::Ty>| -> VReg {
                    let v = as_i64(func, out, x);
                    if t == Some(hir::Ty::Str) {
                        return v;
                    }
                    let s = func.new_reg(MTy::I64);
                    out.push(MInst::Call { dst: Some(s), callee: Callee::Runtime(Rt::IntToStr), args: alloc::vec![v] });
                    s
                };
                let av = to_str(func, out, *a, ta);
                let bv = to_str(func, out, *b, tb);
                match op {
                    hir::BinOp::Add => {
                        let tmp = func.new_reg(MTy::I64);
                        out.push(MInst::Call { dst: Some(tmp), callee: Callee::Runtime(Rt::StrConcat), args: alloc::vec![av, bv] });
                        store_into(func, out, *r, tmp, MTy::I64);
                        return Ok(());
                    }
                    hir::BinOp::Eq | hir::BinOp::Ne => {
                        let tmp = func.new_reg(MTy::I64);
                        out.push(MInst::Call { dst: Some(tmp), callee: Callee::Runtime(Rt::StrEq), args: alloc::vec![av, bv] });
                        if matches!(op, hir::BinOp::Ne) {
                            let z = const_i64(func, out, 0);
                            let c = func.new_reg(MTy::I8);
                            out.push(MInst::Cmp { dst: c, pred: MCmp::Eq, ty: MTy::I64, a: tmp, b: z });
                            store_into(func, out, *r, c, MTy::I8);
                        } else {
                            store_into(func, out, *r, tmp, MTy::I64);
                        }
                        return Ok(());
                    }
                    _ => {
                        return Err(format!("mir: unsupported string BinOp {:?}", op));
                    }
                }
            }
            let _ = f;
            let dst = *r as VReg;
            // Operand width: for a COMPARISON the operands are the *operand* width (the result is a
            // Bool/I8). For arithmetic, the operand width is the destination's width (HIR inserts
            // as_i32/TruncI32 so results line up).
            let ty = if op.is_compare() {
                ty_of(*a, func)
            } else {
                ty_of(*r, func)
            };
            let a2 = coerce(func, out, *a as VReg, ty);
            let b2 = coerce(func, out, *b as VReg, ty);
            match op {
                hir::BinOp::And => {
                    let ca = cmp_ne_zero(func, out, a2, ty);
                    let cb = cmp_ne_zero(func, out, b2, ty);
                    let andv = func.new_reg(MTy::I8);
                    out.push(MInst::Bin { dst: andv, op: MBin::And, ty: MTy::I8, a: ca, b: cb });
                    store_into(func, out, *r, andv, MTy::I8);
                }
                hir::BinOp::Or => {
                    let ca = cmp_ne_zero(func, out, a2, ty);
                    let cb = cmp_ne_zero(func, out, b2, ty);
                    let orv = func.new_reg(MTy::I8);
                    out.push(MInst::Bin { dst: orv, op: MBin::Or, ty: MTy::I8, a: ca, b: cb });
                    store_into(func, out, *r, orv, MTy::I8);
                }
                _ if op.is_compare() => {
                    let pred = match op {
                        hir::BinOp::Eq => MCmp::Eq,
                        hir::BinOp::Ne => MCmp::Ne,
                        hir::BinOp::Lt => MCmp::LtS,
                        hir::BinOp::Gt => MCmp::GtS,
                        hir::BinOp::Le => MCmp::LeS,
                        hir::BinOp::Ge => MCmp::GeS,
                        hir::BinOp::LtU => MCmp::LtU,
                        hir::BinOp::GtU => MCmp::GtU,
                        hir::BinOp::LeU => MCmp::LeU,
                        hir::BinOp::GeU => MCmp::GeU,
                        _ => unreachable!(),
                    };
                    let c = func.new_reg(MTy::I8);
                    out.push(MInst::Cmp { dst: c, pred, ty, a: a2, b: b2 });
                    // HIR compare result is Bool (I8) or I64 (as_i32'd context): match dst type.
                    let dst = *r as VReg;
                    let td = func.ty_of(dst).unwrap_or(MTy::I8);
                    if td == MTy::I8 {
                        out.push(MInst::Copy { dst, src: c });
                    } else {
                        out.push(MInst::Cast { dst, from: MTy::I8, to: td, src: c });
                    }
                }
                _ => {
                    let (mop, signed_ty) = map_bin(*op)?;
                    let _ = signed_ty;
                    out.push(MInst::Bin { dst, op: mop, ty, a: a2, b: b2 });
                }
            }
        }
        I::Neg(r, a) => {
            let ty = ty_of(*r, func);
            if ty.is_float() {
                // float negation: multiply by -1.0 constant
                let neg1 = func.new_reg(ty);
                let bits: i64 = if ty == MTy::F64 { (-1.0f64).to_bits() as i64 } else { (-1.0f32).to_bits() as i64 };
                out.push(MInst::Const { dst: neg1, ty, val: bits });
                let dst = *r as VReg;
                out.push(MInst::Bin { dst, op: MBin::Mul, ty, a: *a as VReg, b: neg1 });
            } else {
                let dst = *r as VReg;
                let av = coerce(func, out, *a as VReg, ty);
                out.push(MInst::UnOp { dst, op: MUn::Neg, ty, a: av });
            }
        }
        I::Not(r, a) => {
            let ty = ty_of(*r, func);
            let av = coerce(func, out, *a as VReg, ty);
            let c = cmp_ne_zero(func, out, av, ty);
            let one = func.new_reg(MTy::I8);
            out.push(MInst::Const { dst: one, ty: MTy::I8, val: 1 });
            let inv = func.new_reg(MTy::I8);
            out.push(MInst::Bin { dst: inv, op: MBin::Xor, ty: MTy::I8, a: c, b: one });
            let dst = *r as VReg;
            let td = func.ty_of(dst).unwrap_or(MTy::I8);
            if td == MTy::I8 {
                out.push(MInst::Copy { dst, src: inv });
            } else {
                out.push(MInst::Cast { dst, from: MTy::I8, to: td, src: inv });
            }
        }
        I::TruncI32(r, a) => {
            let src = coerce(func, out, *a as VReg, MTy::I64);
            let narrow = func.new_reg(MTy::I32);
            out.push(MInst::Cast { dst: narrow, from: MTy::I64, to: MTy::I32, src });
            let dst = *r as VReg;
            let td = func.ty_of(dst).unwrap_or(MTy::I64);
            if td == MTy::I32 {
                out.push(MInst::Copy { dst, src: narrow });
            } else {
                out.push(MInst::Cast { dst, from: MTy::I32, to: td, src: narrow });
            }
        }
        I::Select(r, c, a, b) => {
            let ty = ty_of(*r, func);
            let cond = coerce(func, out, *c as VReg, MTy::I8);
            let aa = coerce(func, out, *a as VReg, ty);
            let bb = coerce(func, out, *b as VReg, ty);
            out.push(MInst::Select { dst: *r as VReg, ty, cond, a: aa, b: bb });
        }
        I::Call(r, fi, args) => {
            let (ptys, ret) = sigs
                .get(*fi as usize)
                .cloned()
                .ok_or_else(|| format!("mir: call target {} out of range", fi))?;
            let mut av = Vec::with_capacity(args.len());
            for (k, &a) in args.iter().enumerate() {
                let want = ptys.get(k).copied().unwrap_or(MTy::I64);
                av.push(coerce(func, out, a as VReg, want));
            }
            // Call result goes into a typed temp, then into the HIR register slot (casting if the
            // callee's declared return width differs from the HIR register's mapped type).
            if ret == MTy::Unit {
                out.push(MInst::Call { dst: None, callee: Callee::Direct(*fi as FuncId), args: av });
            } else {
                let tmp = func.new_reg(ret);
                out.push(MInst::Call { dst: Some(tmp), callee: Callee::Direct(*fi as FuncId), args: av });
                store_into(func, out, *r, tmp, ret);
            }
        }
        I::CallExtern(r, name, args) => {
            let fi = *fnames
                .get(name)
                .ok_or_else(|| format!("mir: unresolved extern `{}` (link before MIR lowering)", name))?;
            let (ptys, ret) = sigs
                .get(fi as usize)
                .cloned()
                .ok_or_else(|| format!("mir: extern target {} out of range", fi))?;
            let mut av = Vec::with_capacity(args.len());
            for (k, &a) in args.iter().enumerate() {
                let want = ptys.get(k).copied().unwrap_or(MTy::I64);
                av.push(coerce(func, out, a as VReg, want));
            }
            if ret == MTy::Unit {
                out.push(MInst::Call { dst: None, callee: Callee::Direct(fi as FuncId), args: av });
            } else {
                let tmp = func.new_reg(ret);
                out.push(MInst::Call { dst: Some(tmp), callee: Callee::Direct(fi as FuncId), args: av });
                store_into(func, out, *r, tmp, ret);
            }
        }
        I::Builtin(r, b, args) => lower_builtin(func, out, *r as VReg, *b, args, f)?,
        I::Print(reg) => {
            let t = f.types.get(*reg as usize).copied().unwrap_or(hir::Ty::I64);
            match t {
                hir::Ty::F64 | hir::Ty::F32 => {
                    let v = *reg as VReg;
                    out.push(MInst::Call { dst: None, callee: Callee::Runtime(Rt::PrintF64), args: alloc::vec![v] });
                }
                hir::Ty::Str => {
                    let v = as_i64(func, out, *reg);
                    out.push(MInst::Call { dst: None, callee: Callee::Runtime(Rt::PrintStr), args: alloc::vec![v] });
                }
                hir::Ty::Bool => {
                    // booleans print as `true`/`false` (matching the HIR interpreter)
                    let v = coerce(func, out, *reg as VReg, MTy::I64);
                    let is_true = func.new_reg(MTy::I8);
                    let zero = const_i64(func, out, 0);
                    out.push(MInst::Cmp { dst: is_true, pred: MCmp::Ne, ty: MTy::I64, a: v, b: zero });
                    // pick the "true"/"false" string global
                    let gid_true = globals.len() as GlobalId;
                    let mut tb = b"true".to_vec(); tb.push(0);
                    globals.push(Global { name: format!("__str_{}", gid_true), bytes: tb, is_str: true });
                    let gid_false = globals.len() as GlobalId;
                    let mut fb = b"false".to_vec(); fb.push(0);
                    globals.push(Global { name: format!("__str_{}", gid_false), bytes: fb, is_str: true });
                    let pt = func.new_reg(MTy::Ptr);
                    out.push(MInst::AddrOf { dst: pt, global: gid_true });
                    let ht = func.new_reg(MTy::I64);
                    out.push(MInst::Cast { dst: ht, from: MTy::Ptr, to: MTy::I64, src: pt });
                    let pf = func.new_reg(MTy::Ptr);
                    out.push(MInst::AddrOf { dst: pf, global: gid_false });
                    let hf = func.new_reg(MTy::I64);
                    out.push(MInst::Cast { dst: hf, from: MTy::Ptr, to: MTy::I64, src: pf });
                    let pick = func.new_reg(MTy::I64);
                    out.push(MInst::Select { dst: pick, ty: MTy::I64, cond: is_true, a: ht, b: hf });
                    out.push(MInst::Call { dst: None, callee: Callee::Runtime(Rt::PrintStr), args: alloc::vec![pick] });
                }
                hir::Ty::Unit => {
                    // A Unit-typed value is dynamic: it can be a scalar loaded from a ref cell
                    // (prints as an integer) or a structural aggregate handle (list/record/object).
                    // The low-level ABI has no structural printer, so fall back to the integer
                    // form — documented limitation; structural printing stays on the legacy path.
                    let v = coerce(func, out, *reg as VReg, MTy::I64);
                    out.push(MInst::Call { dst: None, callee: Callee::Runtime(Rt::PrintI64), args: alloc::vec![v] });
                }
                _ => {
                    let v = coerce(func, out, *reg as VReg, MTy::I64);
                    out.push(MInst::Call { dst: None, callee: Callee::Runtime(Rt::PrintI64), args: alloc::vec![v] });
                }
            }
        }

        // ---- strings ----
        I::StrLenBytes(r, a) => {
            let av = as_i64(func, out, *a);
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Call { dst: Some(dst), callee: Callee::Runtime(Rt::StrLenBytes), args: alloc::vec![av] });
        }
        I::StrCharCount(r, a) => {
            let av = as_i64(func, out, *a);
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Call { dst: Some(dst), callee: Callee::Runtime(Rt::StrCharCount), args: alloc::vec![av] });
        }

        // ---- collections / arrays / objects ----
        I::CollOp(r, op, args) => lower_collop(func, out, *r as VReg, *op, args, f)?,
        I::MapOp(r, op, args) => lower_mapop(func, out, *r as VReg, *op, args, f)?,
        I::VecOp(r, op, args) => lower_vecop(func, out, *r as VReg, *op, args, f)?,
        I::ArrOp(r, op, args) => lower_arrop(func, out, *r as VReg, op.clone(), args, f)?,
        I::NewAgg(r, vals) => {
            // Block layout: [len @0][e0 @8]... so `AggGet`/`AggSet` can bounds-check and copy.
            let n = vals.len() as i64;
            let size = const_i64(func, out, (n + 1) * 8);
            let raw = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(raw), callee: Callee::Runtime(Rt::Alloc), args: alloc::vec![size] });
            let ptr = handle_to_ptr(func, out, raw);
            let len = const_i64(func, out, n);
            out.push(MInst::Store { ty: MTy::I64, addr: ptr, val: len });
            for (i, &v) in vals.iter().enumerate() {
                let off = const_i64(func, out, (i + 1) as i64);
                let addr = func.new_reg(MTy::Ptr);
                out.push(MInst::Gep { dst: addr, base: ptr, idx: off, scale: 8 });
                let vv = as_i64(func, out, v);
                out.push(MInst::Store { ty: MTy::I64, addr, val: vv });
            }
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Cast { dst, from: MTy::Ptr, to: MTy::I64, src: ptr });
        }
        I::AggGet(r, agg, idx) => {
            // Layout [len][e0..]; out-of-range (neg or >= len) yields 0.
            let base = { let h = as_i64(func, out, *agg); handle_to_ptr(func, out, h) };
            let i64v = coerce(func, out, *idx as VReg, MTy::I64);
            let len = func.new_reg(MTy::I64);
            out.push(MInst::Load { dst: len, ty: MTy::I64, addr: base });
            let zero = const_i64(func, out, 0);
            let neg = func.new_reg(MTy::I8);
            out.push(MInst::Cmp { dst: neg, pred: MCmp::LtS, ty: MTy::I64, a: i64v, b: zero });
            let ge = func.new_reg(MTy::I8);
            out.push(MInst::Cmp { dst: ge, pred: MCmp::GeS, ty: MTy::I64, a: i64v, b: len });
            let oob = func.new_reg(MTy::I8);
            out.push(MInst::Bin { dst: oob, op: MBin::Or, ty: MTy::I8, a: neg, b: ge });
            // clamp index for the (speculative) load: safe_idx = oob ? 0 : idx
            let one = const_i64(func, out, 1);
            let safe_i = func.new_reg(MTy::I64);
            out.push(MInst::Select { dst: safe_i, ty: MTy::I64, cond: oob, a: zero, b: i64v });
            let off = func.new_reg(MTy::I64);
            out.push(MInst::Bin { dst: off, op: MBin::Add, ty: MTy::I64, a: safe_i, b: one });
            let addr = func.new_reg(MTy::Ptr);
            out.push(MInst::Gep { dst: addr, base, idx: off, scale: 8 });
            let v = func.new_reg(MTy::I64);
            out.push(MInst::Load { dst: v, ty: MTy::I64, addr });
            let outv = func.new_reg(MTy::I64);
            out.push(MInst::Select { dst: outv, ty: MTy::I64, cond: oob, a: zero, b: v });
            let dst = *r as VReg;
            let td = func.ty_of(dst).unwrap_or(MTy::I64);
            if td == MTy::I64 { out.push(MInst::Copy { dst, src: outv }); }
            else { out.push(MInst::Cast { dst, from: MTy::I64, to: td, src: outv }); }
        }
        I::AggSet(r, agg, idx, val) => {
            // Functional update: a NEW aggregate block with the element replaced (the original is
            // unchanged). Implemented by the MIR-written runtime helper `__rt_agg_set`.
            let av = as_i64(func, out, *agg);
            let iv = coerce(func, out, *idx as VReg, MTy::I64);
            let vv = as_i64(func, out, *val);
            let tmp = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(tmp), callee: Callee::Runtime(Rt::AggSet), args: alloc::vec![av, iv, vv] });
            store_into(func, out, *r, tmp, MTy::I64);
        }
        I::NewRec(r, fs) => {
            let n = fs.len() as i64;
            let size = const_i64(func, out, n * 8);
            let raw = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(raw), callee: Callee::Runtime(Rt::Alloc), args: alloc::vec![size] });
            let ptr = handle_to_ptr(func, out, raw);
            for (i, (_n, v)) in fs.iter().enumerate() {
                let off = const_i64(func, out, i as i64);
                let addr = func.new_reg(MTy::Ptr);
                out.push(MInst::Gep { dst: addr, base: ptr, idx: off, scale: 8 });
                let vv = as_i64(func, out, *v);
                out.push(MInst::Store { ty: MTy::I64, addr, val: vv });
            }
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Cast { dst, from: MTy::Ptr, to: MTy::I64, src: ptr });
        }
        I::FieldGet(r, rec, name) => {
            let idx = field_idx(fields, name)?;
            let base = { let h = as_i64(func, out, *rec); handle_to_ptr(func, out, h) };
            let off = const_i64(func, out, idx as i64);
            let addr = func.new_reg(MTy::Ptr);
            out.push(MInst::Gep { dst: addr, base, idx: off, scale: 8 });
            let v = func.new_reg(MTy::I64);
            out.push(MInst::Load { dst: v, ty: MTy::I64, addr });
            let dst = *r as VReg;
            let td = func.ty_of(dst).unwrap_or(MTy::I64);
            if td == MTy::I64 { out.push(MInst::Copy { dst, src: v }); }
            else { out.push(MInst::Cast { dst, from: MTy::I64, to: td, src: v }); }
        }
        I::FieldSet(r, rec, name, val) => {
            let idx = field_idx(fields, name)?;
            let base = { let h = as_i64(func, out, *rec); handle_to_ptr(func, out, h) };
            let off = const_i64(func, out, idx as i64);
            let addr = func.new_reg(MTy::Ptr);
            out.push(MInst::Gep { dst: addr, base, idx: off, scale: 8 });
            let vv = as_i64(func, out, *val);
            out.push(MInst::Store { ty: MTy::I64, addr, val: vv });
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Cast { dst, from: MTy::Ptr, to: MTy::I64, src: base });
        }
        I::NewObj(r, fs) => {
            let n = fs.len() as i64;
            let size = const_i64(func, out, n * 8);
            let raw = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(raw), callee: Callee::Runtime(Rt::Alloc), args: alloc::vec![size] });
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Copy { dst, src: raw });
        }
        I::ObjGet(r, obj, name) => {
            let idx = field_idx(fields, name)?;
            let base = { let h = as_i64(func, out, *obj); handle_to_ptr(func, out, h) };
            let off = const_i64(func, out, idx as i64);
            let addr = func.new_reg(MTy::Ptr);
            out.push(MInst::Gep { dst: addr, base, idx: off, scale: 8 });
            let v = func.new_reg(MTy::I64);
            out.push(MInst::Load { dst: v, ty: MTy::I64, addr });
            let dst = *r as VReg;
            let td = func.ty_of(dst).unwrap_or(MTy::I64);
            if td == MTy::I64 { out.push(MInst::Copy { dst, src: v }); }
            else { out.push(MInst::Cast { dst, from: MTy::I64, to: td, src: v }); }
        }
        I::ObjSet(obj, name, val) => {
            let idx = field_idx(fields, name)?;
            let base = { let h = as_i64(func, out, *obj); handle_to_ptr(func, out, h) };
            let off = const_i64(func, out, idx as i64);
            let addr = func.new_reg(MTy::Ptr);
            out.push(MInst::Gep { dst: addr, base, idx: off, scale: 8 });
            let vv = as_i64(func, out, *val);
            out.push(MInst::Store { ty: MTy::I64, addr, val: vv });
        }
        I::ObjRetain(a) => {
            let av = as_i64(func, out, *a);
            out.push(MInst::Call { dst: None, callee: Callee::Runtime(Rt::Retain), args: alloc::vec![av] });
        }
        I::ObjRelease(a) => {
            let av = as_i64(func, out, *a);
            out.push(MInst::Call { dst: None, callee: Callee::Runtime(Rt::Release), args: alloc::vec![av] });
        }
        I::ObjRoot(a) => {
            let av = as_i64(func, out, *a);
            out.push(MInst::Call { dst: None, callee: Callee::Runtime(Rt::GcRoot), args: alloc::vec![av] });
        }

        // ---- raw memory (manual model) ----
        I::MemAlloc(r, nfields) => {
            let size = const_i64(func, out, (*nfields as i64) * 8);
            let raw = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(raw), callee: Callee::Runtime(Rt::Alloc), args: alloc::vec![size] });
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Copy { dst, src: raw });
        }
        I::MemLoad(r, addr) => {
            let base = { let h = as_i64(func, out, *addr); handle_to_ptr(func, out, h) };
            let v = func.new_reg(MTy::I64);
            out.push(MInst::Load { dst: v, ty: MTy::I64, addr: base });
            let dst = *r as VReg;
            let td = func.ty_of(dst).unwrap_or(MTy::I64);
            if td == MTy::I64 { out.push(MInst::Copy { dst, src: v }); }
            else { out.push(MInst::Cast { dst, from: MTy::I64, to: td, src: v }); }
        }
        I::MemStore(addr, val) => {
            let base = { let h = as_i64(func, out, *addr); handle_to_ptr(func, out, h) };
            let vv = as_i64(func, out, *val);
            out.push(MInst::Store { ty: MTy::I64, addr: base, val: vv });
        }
        I::MemLoadN(r, addr, width) => {
            let base = { let h = as_i64(func, out, *addr); handle_to_ptr(func, out, h) };
            let xty = match width { 1 => MTy::I8, 2 => MTy::I16, 4 => MTy::I32, _ => MTy::I64 };
            let v = func.new_reg(xty);
            out.push(MInst::Load { dst: v, ty: xty, addr: base });
            let dst = *r as VReg;
            let td = func.ty_of(dst).unwrap_or(MTy::I64);
            if td == xty { out.push(MInst::Copy { dst, src: v }); }
            else { out.push(MInst::Cast { dst, from: xty, to: td, src: v }); }
        }
        I::MemStoreN(addr, val, width) => {
            let base = { let h = as_i64(func, out, *addr); handle_to_ptr(func, out, h) };
            let xty = match width { 1 => MTy::I8, 2 => MTy::I16, 4 => MTy::I32, _ => MTy::I64 };
            let vv = coerce(func, out, *val as VReg, xty);
            out.push(MInst::Store { ty: xty, addr: base, val: vv });
        }

        // ---- exceptions (runtime calls) ----
        I::Raise(v, tag) => {
            let vv = coerce(func, out, *v as VReg, MTy::I64);
            let tt = as_i64(func, out, *tag);
            out.push(MInst::Call { dst: None, callee: Callee::Runtime(Rt::Raise), args: alloc::vec![vv, tt] });
        }
        I::ExcPending(r) => {
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Call { dst: Some(dst), callee: Callee::Runtime(Rt::ExcPending), args: Vec::new() });
        }
        I::ExcTakeValue(r) => {
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Call { dst: Some(dst), callee: Callee::Runtime(Rt::ExcTakeValue), args: Vec::new() });
        }
        I::ExcTakeTag(r) => {
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Call { dst: Some(dst), callee: Callee::Runtime(Rt::ExcTakeTag), args: Vec::new() });
        }

        // ---- concurrency (structured coroutine primitives -> runtime) ----
        I::SpawnTask(r, fi, args) => {
            // Spawn a task running function `fi` with its integer arguments. The runtime ABI
            // carries the function index + argument count + up to 6 words; each target maps this
            // onto its own scheduler (virtual thread / OS thread / BEAM process / JS promise /
            // clone goroutine) and returns a task handle that `Await` joins.
            if args.len() > 6 {
                return Err(format!("mir: SpawnTask supports at most 6 arguments (got {})", args.len()));
            }
            let mut call_args: Vec<VReg> = Vec::new();
            let fidx = const_i64(func, out, *fi as i64);
            call_args.push(fidx);
            let argc = const_i64(func, out, args.len() as i64);
            call_args.push(argc);
            for i in 0..6 {
                match args.get(i) {
                    Some(&a) => call_args.push(coerce(func, out, a as VReg, MTy::I64)),
                    None => call_args.push(const_i64(func, out, 0)),
                }
            }
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Call { dst: Some(dst), callee: Callee::Runtime(Rt::SpawnArgs), args: call_args });
        }
        I::Await(r, h) => {
            let hv = coerce(func, out, *h as VReg, MTy::I64);
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Call { dst: Some(dst), callee: Callee::Runtime(Rt::Await), args: alloc::vec![hv] });
        }

        // ---- misc ----
        I::TyOf(r, a) => {
            // The runtime type tag is statically known from the HIR type: 0=Int, 1=Bool, 2=Array,
            // 3=other (Str/Unit/float) — matching the interpreter's tag rule. Lower as a constant
            // (no runtime call needed), so every backend supports TyOf automatically.
            let t = f.types.get(*a as usize).copied().unwrap_or(hir::Ty::I64);
            let tag: i64 = match t {
                hir::Ty::I64 | hir::Ty::I32 | hir::Ty::I16 | hir::Ty::I8 if t != hir::Ty::Bool => 0,
                hir::Ty::Bool => 1,
                _ => 3,
            };
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Const { dst, ty: MTy::I64, val: tag });
        }
        I::FnAddr(r, fi) => {
            let p = func.new_reg(MTy::Ptr);
            out.push(MInst::FuncAddr { dst: p, func: *fi as FuncId });
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Cast { dst, from: MTy::Ptr, to: MTy::I64, src: p });
        }

        // ---- local frames (slots in a runtime-allocated word block) ----
        I::LocalAlloc(r, n) => {
            // frame = Alloc(n*8) block of i64 words (zeroed); handle word == base pointer
            let size = const_i64(func, out, (*n as i64) * 8);
            let raw = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(raw), callee: Callee::Runtime(Rt::Alloc), args: alloc::vec![size] });
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Copy { dst, src: raw });
        }
        I::LocalGet(r, base, idx) => {
            let b = coerce(func, out, *base as VReg, MTy::I64);
            let i = coerce(func, out, *idx as VReg, MTy::I64);
            let bp = handle_to_ptr(func, out, b);
            let addr = func.new_reg(MTy::Ptr);
            out.push(MInst::Gep { dst: addr, base: bp, idx: i, scale: 8 });
            let v = func.new_reg(MTy::I64);
            out.push(MInst::Load { dst: v, ty: MTy::I64, addr });
            store_into(func, out, *r, v, MTy::I64);
        }
        I::LocalSet(base, idx, val) => {
            let b = coerce(func, out, *base as VReg, MTy::I64);
            let i = coerce(func, out, *idx as VReg, MTy::I64);
            let bp = handle_to_ptr(func, out, b);
            let addr = func.new_reg(MTy::Ptr);
            out.push(MInst::Gep { dst: addr, base: bp, idx: i, scale: 8 });
            let v = as_i64(func, out, *val);
            out.push(MInst::Store { ty: MTy::I64, addr, val: v });
        }

        // ---- reference cells (heap block of one i64 word) ----
        I::RefNew(r, v) => {
            let size = const_i64(func, out, 8);
            let raw = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(raw), callee: Callee::Runtime(Rt::Alloc), args: alloc::vec![size] });
            let bp = handle_to_ptr(func, out, raw);
            let vv = as_i64(func, out, *v);
            out.push(MInst::Store { ty: MTy::I64, addr: bp, val: vv });
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Copy { dst, src: raw });
        }
        I::RefGet(r, c) => {
            let h = as_i64(func, out, *c);
            let bp = handle_to_ptr(func, out, h);
            let v = func.new_reg(MTy::I64);
            out.push(MInst::Load { dst: v, ty: MTy::I64, addr: bp });
            store_into(func, out, *r, v, MTy::I64);
        }
        I::RefSet(c, v) => {
            let h = as_i64(func, out, *c);
            let bp = handle_to_ptr(func, out, h);
            let vv = as_i64(func, out, *v);
            out.push(MInst::Store { ty: MTy::I64, addr: bp, val: vv });
        }

        // ---- handle table (identity on non-moving targets) ----
        I::HandleNew(r, ptr, _slot) => {
            let v = as_i64(func, out, *ptr);
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Copy { dst, src: v });
        }
        I::HandleGet(r, h) => {
            let v = as_i64(func, out, *h);
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Copy { dst, src: v });
        }

        // ---- static closures/thunks: the closure value is a pointer to the target function ----
        I::MakeClosure(r, fi, caps) => {
            let _ = caps;
            let p = func.new_reg(MTy::Ptr);
            out.push(MInst::FuncAddr { dst: p, func: *fi as FuncId });
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Cast { dst, from: MTy::Ptr, to: MTy::I64, src: p });
        }
        I::MakeThunk(r, fi, caps) => {
            let _ = caps;
            let p = func.new_reg(MTy::Ptr);
            out.push(MInst::FuncAddr { dst: p, func: *fi as FuncId });
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Cast { dst, from: MTy::Ptr, to: MTy::I64, src: p });
        }
        // ---- closure calls: static target + captures resolved at lowering time ----
        I::CallInd(r, freg, arg) => {
            let (tgt, caps) = closures
                .get(freg)
                .cloned()
                .ok_or_else(|| String::from("mir: CallInd on a non-closure register"))?;
            let mut av: Vec<VReg> = caps.iter().map(|&c| c as VReg).collect();
            if !args_have_sig(&tgt, sigs, av.len() + 1) { return Err(String::from("mir: CallInd arity")); }
            av.push(*arg as VReg);
            let (ptys, ret) = sigs[tgt as usize].clone();
            let av: Vec<VReg> = av.iter().enumerate().map(|(k, &a)| coerce(func, out, a, ptys.get(k).copied().unwrap_or(MTy::I64))).collect();
            if ret == MTy::Unit {
                out.push(MInst::Call { dst: None, callee: Callee::Direct(tgt as FuncId), args: av });
            } else {
                let tmp = func.new_reg(ret);
                out.push(MInst::Call { dst: Some(tmp), callee: Callee::Direct(tgt as FuncId), args: av });
                store_into(func, out, *r, tmp, ret);
            }
        }
        I::CallInd2(r, freg, a1, a2) => {
            let (tgt, caps) = closures
                .get(freg)
                .cloned()
                .ok_or_else(|| String::from("mir: CallInd2 on a non-closure register"))?;
            let mut av: Vec<VReg> = caps.iter().map(|&c| c as VReg).collect();
            av.push(*a1 as VReg);
            av.push(*a2 as VReg);
            let (ptys, ret) = sigs[tgt as usize].clone();
            let av: Vec<VReg> = av.iter().enumerate().map(|(k, &a)| coerce(func, out, a, ptys.get(k).copied().unwrap_or(MTy::I64))).collect();
            if ret == MTy::Unit {
                out.push(MInst::Call { dst: None, callee: Callee::Direct(tgt as FuncId), args: av });
            } else {
                let tmp = func.new_reg(ret);
                out.push(MInst::Call { dst: Some(tmp), callee: Callee::Direct(tgt as FuncId), args: av });
                store_into(func, out, *r, tmp, ret);
            }
        }
        I::Apply(r, freg, args) => {
            let (tgt, caps) = closures
                .get(freg)
                .cloned()
                .ok_or_else(|| String::from("mir: Apply on a non-closure register"))?;
            let mut av: Vec<VReg> = caps.iter().map(|&c| c as VReg).collect();
            for &a in args { av.push(a as VReg); }
            let (ptys, ret) = sigs[tgt as usize].clone();
            let av: Vec<VReg> = av.iter().enumerate().map(|(k, &a)| coerce(func, out, a, ptys.get(k).copied().unwrap_or(MTy::I64))).collect();
            if ret == MTy::Unit {
                out.push(MInst::Call { dst: None, callee: Callee::Direct(tgt as FuncId), args: av });
            } else {
                let tmp = func.new_reg(ret);
                out.push(MInst::Call { dst: Some(tmp), callee: Callee::Direct(tgt as FuncId), args: av });
                store_into(func, out, *r, tmp, ret);
            }
        }
        I::Force(r, thunk) => {
            let _ = r;
            let (tgt, caps) = closures
                .get(thunk)
                .cloned()
                .ok_or_else(|| String::from("mir: Force on a non-thunk register"))?;
            // Evaluate the thunk's body once (call with its captures). (Memoisation of repeated
            // Force is the caller's concern; HIR emits Force once per binding site.)
            let (ptys, ret) = sigs[tgt as usize].clone();
            let av: Vec<VReg> = caps
                .iter()
                .enumerate()
                .map(|(k, &c)| coerce(func, out, c as VReg, ptys.get(k).copied().unwrap_or(MTy::I64)))
                .collect();
            if ret == MTy::Unit {
                out.push(MInst::Call { dst: None, callee: Callee::Direct(tgt as FuncId), args: av });
            } else {
                let tmp = func.new_reg(ret);
                out.push(MInst::Call { dst: Some(tmp), callee: Callee::Direct(tgt as FuncId), args: av });
                store_into(func, out, *r, tmp, ret);
            }
        }

        // ---- heap compaction (runtime call; targets with a moving collector implement it) ----
        I::GcCompact(r, roots) => {
            let rv = coerce(func, out, *roots as VReg, MTy::I64);
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Call { dst: Some(dst), callee: Callee::Runtime(Rt::GcCompact), args: alloc::vec![rv] });
        }

        // ---- actor / Nodule mailboxes (runtime calls; base model is a local mailbox) ----
        I::SendMsg(tag, val) => {
            let tv = as_i64(func, out, *tag);
            let vv = coerce(func, out, *val as VReg, MTy::I64);
            out.push(MInst::Call { dst: None, callee: Callee::Runtime(Rt::MsgSend), args: alloc::vec![tv, vv] });
        }
        I::SendMsgTo(to, val) => {
            let tv = coerce(func, out, *to as VReg, MTy::I64);
            let vv = coerce(func, out, *val as VReg, MTy::I64);
            out.push(MInst::Call { dst: None, callee: Callee::Runtime(Rt::MsgSendTo), args: alloc::vec![tv, vv] });
        }
        I::RecvMsg(r) => {
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Call { dst: Some(dst), callee: Callee::Runtime(Rt::MsgRecv), args: Vec::new() });
        }
        I::RecvAny(r) => {
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Call { dst: Some(dst), callee: Callee::Runtime(Rt::MsgRecv), args: Vec::new() });
        }
        I::RecvTag(r, tag) => {
            let tv = as_i64(func, out, *tag);
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Call { dst: Some(dst), callee: Callee::Runtime(Rt::MsgRecvTag), args: alloc::vec![tv] });
        }

        // ---- host syscall / atomics (runtime calls) ----
        I::Syscall(r, args) => {
            let mut av: Vec<VReg> = Vec::new();
            for k in 0..7 {
                match args.get(k) {
                    Some(&a) => av.push(coerce(func, out, a as VReg, MTy::I64)),
                    None => av.push(const_i64(func, out, 0)),
                }
            }
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Call { dst: Some(dst), callee: Callee::Runtime(Rt::Syscall), args: av });
        }
        I::AtomicOp(r, op, args) => {
            let opcode: i64 = match op {
                hir::AtomicOp::Load => 0,
                hir::AtomicOp::Store => 1,
                hir::AtomicOp::Add => 2,
                hir::AtomicOp::Sub => 3,
                hir::AtomicOp::Xchg => 4,
                hir::AtomicOp::Cas => 5,
                hir::AtomicOp::Fence => 6,
            };
            let opv = const_i64(func, out, opcode);
            let addr = match args.first() {
                Some(&a) => coerce(func, out, a as VReg, MTy::I64),
                None => const_i64(func, out, 0),
            };
            let val = match args.get(1) {
                Some(&a) => coerce(func, out, a as VReg, MTy::I64),
                None => const_i64(func, out, 0),
            };
            let arg2 = match args.get(2) {
                Some(&a) => coerce(func, out, a as VReg, MTy::I64),
                None => const_i64(func, out, 0),
            };
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Call { dst: Some(dst), callee: Callee::Runtime(Rt::Atomic), args: alloc::vec![opv, addr, val, arg2] });
        }

        I::CtxSwitch(save, sp) => {
            let sv = coerce(func, out, *save as VReg, MTy::I64);
            let nv = coerce(func, out, *sp as VReg, MTy::I64);
            out.push(MInst::Call { dst: None, callee: Callee::Runtime(Rt::CtxSwitch), args: alloc::vec![sv, nv] });
        }

        // ---- generators: eager-collection model with a cursor block ----
        I::GenNew(r, fi, args) => {
            // twin = __gen_<fi>; col = ListNew(); twin(col, args...); handle = block of
            // [list @0][cursor @8]; result handle = that block.
            let twin = *gen_twins
                .get(fi)
                .ok_or_else(|| format!("mir: GenNew target {} has no Yield (not a generator)", fi))?;
            let col = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(col), callee: Callee::Runtime(Rt::ListNew), args: Vec::new() });
            // twin signature: (original params..., collector list) — collector is LAST.
            let (ptys, _) = sigs[twin as usize].clone();
            let mut av: Vec<VReg> = Vec::new();
            for (k, &a) in args.iter().enumerate() {
                let want = ptys.get(k).copied().unwrap_or(MTy::I64);
                av.push(coerce(func, out, a as VReg, want));
            }
            av.push(col);
            let ret_ty = sigs[twin as usize].1;
            if ret_ty == MTy::Unit {
                out.push(MInst::Call { dst: None, callee: Callee::Direct(twin as FuncId), args: av });
            } else {
                let ret_tmp = func.new_reg(ret_ty);
                out.push(MInst::Call { dst: Some(ret_tmp), callee: Callee::Direct(twin as FuncId), args: av });
            }
            // cursor block: 16 bytes [col @0][cursor @8]
            let sz = const_i64(func, out, 16);
            let h = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(h), callee: Callee::Runtime(Rt::Alloc), args: alloc::vec![sz] });
            let hp = handle_to_ptr(func, out, h);
            out.push(MInst::Store { ty: MTy::I64, addr: hp, val: col });
            let zero = const_i64(func, out, 0);
            let off8 = const_i64(func, out, 1);
            let a8 = func.new_reg(MTy::Ptr);
            out.push(MInst::Gep { dst: a8, base: hp, idx: off8, scale: 8 });
            out.push(MInst::Store { ty: MTy::I64, addr: a8, val: zero });
            store_into(func, out, *r, h, MTy::I64);
        }
        I::GenStep(vr, found, gen) => {
            // list = h[0]; cur = h[1]; len = ListLen(list); if cur < len { v = ListGet(list,cur);
            // h[1] = cur+1; found=1 } else { v=0; found=0 }
            let h = coerce(func, out, *gen as VReg, MTy::I64);
            let hp = handle_to_ptr(func, out, h);
            let list = func.new_reg(MTy::I64);
            out.push(MInst::Load { dst: list, ty: MTy::I64, addr: hp });
            let off1 = const_i64(func, out, 1);
            let a8 = func.new_reg(MTy::Ptr);
            out.push(MInst::Gep { dst: a8, base: hp, idx: off1, scale: 8 });
            let cur = func.new_reg(MTy::I64);
            out.push(MInst::Load { dst: cur, ty: MTy::I64, addr: a8 });
            let len = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(len), callee: Callee::Runtime(Rt::ListLen), args: alloc::vec![list] });
            let has = func.new_reg(MTy::I8);
            out.push(MInst::Cmp { dst: has, pred: MCmp::LtS, ty: MTy::I64, a: cur, b: len });
            // v = has ? ListGet(list, cur) : 0  (evaluate both? ListGet is safe on OOB -> 0)
            let got = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(got), callee: Callee::Runtime(Rt::ListGet), args: alloc::vec![list, cur] });
            let zero = const_i64(func, out, 0);
            let v = func.new_reg(MTy::I64);
            out.push(MInst::Select { dst: v, ty: MTy::I64, cond: has, a: got, b: zero });
            store_into(func, out, *vr, v, MTy::I64);
            let hasv = func.new_reg(MTy::I64);
            let one0 = const_i64(func, out, 1);
            out.push(MInst::Select { dst: hasv, ty: MTy::I64, cond: has, a: one0, b: zero });
            store_into(func, out, *found, hasv, MTy::I64);
            // cursor++ if has (otherwise keep)
            let cur1 = func.new_reg(MTy::I64);
            out.push(MInst::Bin { dst: cur1, op: MBin::Add, ty: MTy::I64, a: cur, b: one0 });
            let ncur = func.new_reg(MTy::I64);
            out.push(MInst::Select { dst: ncur, ty: MTy::I64, cond: has, a: cur1, b: cur });
            out.push(MInst::Store { ty: MTy::I64, addr: a8, val: ncur });
        }
        I::Yield(val) => {
            // only valid inside a generator twin; the hidden collector list is its last parameter
            let col = *f
                .blocks
                .first()
                .and_then(|b| b.params.last())
                .ok_or_else(|| String::from("mir: Yield outside a generator (no collector param)"))?;
            let v = as_i64(func, out, *val);
            let tmp = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(tmp), callee: Callee::Runtime(Rt::ListPush), args: alloc::vec![col, v] });
            // ListPush may grow: update the collector register in place
            out.push(MInst::Copy { dst: col, src: tmp });
        }

        // ---- scheduler hooks: Tick is a cooperative preemption point, Schedule enqueues a
        // closure as a microtask. Both are no-ops on targets without user scheduling hooks. ----
        I::Tick(hook) => {
            // cooperative preemption point: call the scheduler hook when non-zero (the native
            // runtime does the null check); other targets treat it as a no-op.
            let hv = coerce(func, out, *hook as VReg, MTy::I64);
            out.push(MInst::Call { dst: None, callee: Callee::Runtime(Rt::Tick), args: alloc::vec![hv] });
        }
        I::Schedule(clo) => {
            // no-op (microtask queue lives only in the interpreter); keep the handle alive.
            let _ = clo;
        }
        I::SpawnDyn(r, fidx_reg, args) => {
            // dynamic target: the runtime function index in fidx_reg selects the task function;
            // same runtime call as SpawnTask with a runtime fidx word (SpawnArgs takes the index
            // as its first argument, so a dynamic index works directly).
            if args.len() > 6 {
                return Err(format!("mir: SpawnDyn supports at most 6 arguments (got {})", args.len()));
            }
            let mut call_args: Vec<VReg> = Vec::new();
            call_args.push(coerce(func, out, *fidx_reg as VReg, MTy::I64));
            call_args.push(const_i64(func, out, args.len() as i64));
            for i in 0..6 {
                match args.get(i) {
                    Some(&a) => call_args.push(coerce(func, out, a as VReg, MTy::I64)),
                    None => call_args.push(const_i64(func, out, 0)),
                }
            }
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Call { dst: Some(dst), callee: Callee::Runtime(Rt::SpawnArgs), args: call_args });
        }

        // ---- not yet lowered in this MIR iteration ----
        other => {
            return Err(format!("mir: instruction {:?} not yet lowered to MIR", other));
        }
    }
    Ok(())
}

fn map_bin(op: hir::BinOp) -> Result<(MBin, ()), String> {
    use hir::BinOp as B;
    Ok((
        match op {
            B::Add => MBin::Add,
            B::Sub => MBin::Sub,
            B::Mul => MBin::Mul,
            B::Div => MBin::DivS,
            B::Mod => MBin::RemS,
            B::DivU => MBin::DivU,
            B::ModU => MBin::RemU,
            B::BitAnd => MBin::And,
            B::BitOr => MBin::Or,
            B::BitXor => MBin::Xor,
            B::Shl => MBin::Shl,
            B::Shr => MBin::ShrS,
            _ => return Err(format!("mir: BinOp {:?} not a plain arithmetic op", op)),
        },
        (),
    ))
}

/// Coerce a register to `want`: same type -> itself, else an explicit `Cast`.
fn coerce(func: &mut MFunc, out: &mut Vec<MInst>, r: VReg, want: MTy) -> VReg {
    let t = func.ty_of(r);
    match t {
        Some(t) if t == want => r,
        Some(t) if t.is_int() && want.is_int() => {
            let d = func.new_reg(want);
            out.push(MInst::Cast { dst: d, from: t, to: want, src: r });
            d
        }
        Some(t) if (t == MTy::Ptr && want.is_int()) || (t.is_int() && want == MTy::Ptr) => {
            let d = func.new_reg(want);
            out.push(MInst::Cast { dst: d, from: t, to: want, src: r });
            d
        }
        Some(t) if t.is_float() && want.is_float() => {
            let d = func.new_reg(want);
            out.push(MInst::Cast { dst: d, from: t, to: want, src: r });
            d
        }
        Some(t) => {
            // e.g. I8 (bool) -> I64: integer widen is fine; anything else leaves as-is and lets the
            // verifier complain (a real lowering bug).
            let _ = t;
            let d = func.new_reg(want);
            out.push(MInst::Cast { dst: d, from: t, to: want, src: r });
            d
        }
        None => r,
    }
}

/// Emit copy/cast putting `val` (of MIR type `tval`) into the HIR register slot `r` (whose MIR type
/// is fixed by the HIR register's mapped type).
fn store_into(func: &mut MFunc, out: &mut Vec<MInst>, r: hir::Reg, val: VReg, tval: MTy) {
    let dst = r as VReg;
    let td = func.ty_of(dst).unwrap_or(tval);
    if td == tval {
        out.push(MInst::Copy { dst, src: val });
    } else {
        out.push(MInst::Cast { dst, from: tval, to: td, src: val });
    }
}

fn args_have_sig(tgt: &u16, sigs: &[(Vec<MTy>, MTy)], n: usize) -> bool {
    sigs.get(*tgt as usize).map(|(p, _)| p.len() == n).unwrap_or(false)
}

/// `(r != 0) as I8`.
fn cmp_ne_zero(func: &mut MFunc, out: &mut Vec<MInst>, r: VReg, ty: MTy) -> VReg {
    let z = func.new_reg(ty);
    out.push(MInst::Const { dst: z, ty, val: 0 });
    let c = func.new_reg(MTy::I8);
    out.push(MInst::Cmp { dst: c, pred: MCmp::Ne, ty, a: r, b: z });
    c
}

fn field_idx(fields: &[String], name: &str) -> Result<u32, String> {
    fields
        .iter()
        .position(|n| n == name)
        .map(|i| i as u32)
        .ok_or_else(|| format!("mir: unknown field `{}`", name))
}

fn lower_collop(
    func: &mut MFunc,
    out: &mut Vec<MInst>,
    r: VReg,
    op: hir::CollOp,
    args: &[hir::Reg],
    f: &hir::Func,
) -> Result<(), String> {
    use hir::CollOp as C;
    let a64 = |func: &mut MFunc, out: &mut Vec<MInst>, x: hir::Reg| -> VReg {
        let v = x as VReg;
        let t = func.ty_of(v).unwrap_or(MTy::I64);
        if t == MTy::I64 { v } else { let d = func.new_reg(MTy::I64); out.push(MInst::Cast { dst: d, from: t, to: MTy::I64, src: v }); d }
    };
    let _ = f;
    match op {
        C::NewList => {
            let d = a64(func, out, r);
            // list of the given elements
            out.push(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::ListNew), args: Vec::new() });
            for &x in args {
                let xv = a64(func, out, x);
                let tmp = func.new_reg(MTy::I64);
                out.push(MInst::Call { dst: Some(tmp), callee: Callee::Runtime(Rt::ListPush), args: alloc::vec![d, xv] });
                // ListPush returns the (possibly grown) list: update the list register
                out.push(MInst::Copy { dst: d, src: tmp });
            }
        }
        C::Concat => {
            let d = a64(func, out, r);
            let la = a64(func, out, args[0]);
            let lb = a64(func, out, args[1]);
            // runtime concat: not in the base ABI; implement as copy-and-push via Rt::ListConcat
            out.push(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::ListConcat), args: alloc::vec![la, lb] });
        }
        C::NewDict => {
            let d = a64(func, out, r);
            out.push(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::DictNew), args: Vec::new() });
            let mut i = 0;
            while i + 1 < args.len() {
                let k = a64(func, out, args[i]);
                let v = a64(func, out, args[i + 1]);
                let tmp = func.new_reg(MTy::I64);
                out.push(MInst::Call { dst: Some(tmp), callee: Callee::Runtime(Rt::DictSet), args: alloc::vec![d, k, v] });
                out.push(MInst::Copy { dst: d, src: tmp });
                i += 2;
            }
        }
        C::ListGet => {
            let l = a64(func, out, args[0]);
            let i = a64(func, out, args[1]);
            let d = a64(func, out, r);
            out.push(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::ListGet), args: alloc::vec![l, i] });
        }
        C::ListSet => {
            let l = a64(func, out, args[0]);
            let i = a64(func, out, args[1]);
            let v = a64(func, out, args[2]);
            let d = a64(func, out, r);
            out.push(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::ListSet), args: alloc::vec![l, i, v] });
        }
        C::DictSet => {
            let d0 = a64(func, out, args[0]);
            let k = a64(func, out, args[1]);
            let v = a64(func, out, args[2]);
            let d = a64(func, out, r);
            let tmp = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(tmp), callee: Callee::Runtime(Rt::DictSet), args: alloc::vec![d0, k, v] });
            out.push(MInst::Copy { dst: d, src: tmp });
        }
        C::DictGet => {
            let dd = a64(func, out, args[0]);
            let k = a64(func, out, args[1]);
            let d = a64(func, out, r);
            out.push(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::DictGet), args: alloc::vec![dd, k] });
        }
        C::DictGetOr => {
            let dd = a64(func, out, args[0]);
            let k = a64(func, out, args[1]);
            let dflt = a64(func, out, args[2]);
            let d = a64(func, out, r);
            out.push(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::DictGetOr), args: alloc::vec![dd, k, dflt] });
        }
        C::DictRemove => {
            let dd = a64(func, out, args[0]);
            let k = a64(func, out, args[1]);
            let d = a64(func, out, r);
            out.push(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::DictRemove), args: alloc::vec![dd, k] });
        }
        C::Len => {
            // `Len` is polymorphic over strings, lists and dicts. The operand's HIR type decides
            // the string case (a string handle is a raw pointer, not a list header); lists and
            // dicts share the tagged polymorphic collection layout (see rtlib's `dict_len`).
            let is_str = matches!(f.types.get(args[0] as usize), Some(hir::Ty::Str));
            let c = a64(func, out, args[0]);
            let d = a64(func, out, r);
            let rt = if is_str { Rt::StrLenBytes } else { Rt::ListLen };
            out.push(MInst::Call { dst: Some(d), callee: Callee::Runtime(rt), args: alloc::vec![c] });
        }
        C::Slice => {
            let s = a64(func, out, args[0]);
            let a = a64(func, out, args[1]);
            let b = a64(func, out, args[2]);
            let d = a64(func, out, r);
            out.push(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::StrSlice), args: alloc::vec![s, a, b] });
        }
    }
    Ok(())
}

fn lower_mapop(func: &mut MFunc, out: &mut Vec<MInst>, r: VReg, op: hir::MapKind, args: &[hir::Reg], f: &hir::Func) -> Result<(), String> {
    let _ = f;
    let a64 = |func: &mut MFunc, out: &mut Vec<MInst>, x: hir::Reg| -> VReg {
        let v = x as VReg;
        let t = func.ty_of(v);
        match t {
            Some(MTy::I64) => v,
            Some(t) => { let d = func.new_reg(MTy::I64); out.push(MInst::Cast { dst: d, from: t, to: MTy::I64, src: v }); d }
            None => v,
        }
    };
    match op {
        hir::MapKind::New => {
            let d = a64(func, out, r);
            out.push(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::DictNew), args: Vec::new() });
            let mut i = 0;
            while i + 1 < args.len() {
                let k = a64(func, out, args[i]);
                let v = a64(func, out, args[i + 1]);
                let tmp = func.new_reg(MTy::I64);
                out.push(MInst::Call { dst: Some(tmp), callee: Callee::Runtime(Rt::DictSet), args: alloc::vec![d, k, v] });
                out.push(MInst::Copy { dst: d, src: tmp });
                i += 2;
            }
        }
        hir::MapKind::Get => {
            let m = a64(func, out, args[0]);
            let k = a64(func, out, args[1]);
            let d = a64(func, out, r);
            out.push(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::DictGet), args: alloc::vec![m, k] });
        }
        hir::MapKind::Assoc => {
            // Persistent assoc: copy the map, then insert into the copy (original unchanged).
            let m = a64(func, out, args[0]);
            let k = a64(func, out, args[1]);
            let v = a64(func, out, args[2]);
            let cp = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(cp), callee: Callee::Runtime(Rt::CollCopy), args: alloc::vec![m] });
            let d = a64(func, out, r);
            out.push(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::DictSet), args: alloc::vec![cp, k, v] });
        }
        hir::MapKind::Count => {
            let m = a64(func, out, args[0]);
            let d = a64(func, out, r);
            out.push(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::DictLen), args: alloc::vec![m] });
        }
    }
    Ok(())
}

fn lower_vecop(func: &mut MFunc, out: &mut Vec<MInst>, r: VReg, op: hir::VecOp, args: &[hir::Reg], _f: &hir::Func) -> Result<(), String> {
    let a64 = |func: &mut MFunc, out: &mut Vec<MInst>, x: hir::Reg| -> VReg {
        let v = x as VReg;
        match func.ty_of(v) {
            Some(MTy::I64) => v,
            Some(t) => { let d = func.new_reg(MTy::I64); out.push(MInst::Cast { dst: d, from: t, to: MTy::I64, src: v }); d }
            None => v,
        }
    };
    match op {
        hir::VecOp::New => {
            let d = a64(func, out, r);
            out.push(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::ListNew), args: Vec::new() });
        }
        hir::VecOp::Push => {
            let v = a64(func, out, args[0]);
            let x = a64(func, out, args[1]);
            let d = a64(func, out, r);
            out.push(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::ListPush), args: alloc::vec![v, x] });
        }
        hir::VecOp::Len => {
            let v = a64(func, out, args[0]);
            let d = a64(func, out, r);
            out.push(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::ListLen), args: alloc::vec![v] });
        }
        hir::VecOp::Get => {
            let v = a64(func, out, args[0]);
            let i = a64(func, out, args[1]);
            let d = a64(func, out, r);
            out.push(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::ListGet), args: alloc::vec![v, i] });
        }
        hir::VecOp::Set => {
            let v = a64(func, out, args[0]);
            let i = a64(func, out, args[1]);
            let x = a64(func, out, args[2]);
            let d = a64(func, out, r);
            out.push(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::ListSet), args: alloc::vec![v, i, x] });
        }
    }
    Ok(())
}

fn lower_arrop(func: &mut MFunc, out: &mut Vec<MInst>, r: VReg, op: hir::ArrOp, args: &[hir::Reg], _f: &hir::Func) -> Result<(), String> {
    let _ = r;
    match op {
        hir::ArrOp::Zeros => {
            // n elements of 4-byte int32; allocate n*4 bytes via runtime and return the handle.
            let n = if let Some(&d) = args.first() {
                coerce(func, out, d as VReg, MTy::I64)
            } else {
                const_i64(func, out, 0)
            };
            let size = func.new_reg(MTy::I64);
            let four = const_i64(func, out, 4);
            out.push(MInst::Bin { dst: size, op: MBin::Mul, ty: MTy::I64, a: n, b: four });
            let dst = dst_reg(func, r, MTy::I64);
            out.push(MInst::Call { dst: Some(dst), callee: Callee::Runtime(Rt::Alloc), args: alloc::vec![size] });
        }
        hir::ArrOp::Index | hir::ArrOp::IndexBounded => {
            // 1-based index + 4-byte i32 element: addr = base + (idx-1)*4. Out-of-range reads
            // yield 0 (guarded, no OOB load), matching the legacy native backend: `1 <= idx` and
            // (when the explicit length is present) `idx <= len`.
            let baseh = coerce(func, out, args[0] as VReg, MTy::I64);
            let base = handle_to_ptr(func, out, baseh);
            let idx = coerce(func, out, args[1] as VReg, MTy::I64);
            let one = const_i64(func, out, 1);
            let zero = const_i64(func, out, 0);
            let lo_ok = func.new_reg(MTy::I8);
            out.push(MInst::Cmp { dst: lo_ok, pred: MCmp::GeS, ty: MTy::I64, a: idx, b: one });
            let inb = match (op, args.get(2)) {
                (hir::ArrOp::IndexBounded, Some(&len_reg)) => {
                    let len = coerce(func, out, len_reg as VReg, MTy::I64);
                    let hi_ok = func.new_reg(MTy::I8);
                    out.push(MInst::Cmp { dst: hi_ok, pred: MCmp::LeS, ty: MTy::I64, a: idx, b: len });
                    let and = func.new_reg(MTy::I8);
                    out.push(MInst::Bin { dst: and, op: MBin::And, ty: MTy::I8, a: lo_ok, b: hi_ok });
                    and
                }
                _ => lo_ok,
            };
            // safe index for the speculative load: 1 when out of bounds so `base + 0` is read
            // (the loaded value is discarded by the select below).
            let safe_idx = func.new_reg(MTy::I64);
            out.push(MInst::Select { dst: safe_idx, ty: MTy::I64, cond: inb, a: idx, b: one });
            let i0 = func.new_reg(MTy::I64);
            out.push(MInst::Bin { dst: i0, op: MBin::Sub, ty: MTy::I64, a: safe_idx, b: one });
            let addr = func.new_reg(MTy::Ptr);
            out.push(MInst::Gep { dst: addr, base, idx: i0, scale: 4 });
            let v = func.new_reg(MTy::I32);
            out.push(MInst::Load { dst: v, ty: MTy::I32, addr });
            let v64 = func.new_reg(MTy::I64);
            out.push(MInst::Cast { dst: v64, from: MTy::I32, to: MTy::I64, src: v });
            let outv = func.new_reg(MTy::I64);
            out.push(MInst::Select { dst: outv, ty: MTy::I64, cond: inb, a: v64, b: zero });
            let dst = r;
            let td = func.ty_of(dst).unwrap_or(MTy::I64);
            if td == MTy::I64 {
                out.push(MInst::Copy { dst, src: outv });
            } else if td == MTy::I32 {
                out.push(MInst::Cast { dst, from: MTy::I64, to: MTy::I32, src: outv });
            } else {
                out.push(MInst::Cast { dst, from: MTy::I64, to: td, src: outv });
            }
        }
        hir::ArrOp::Set | hir::ArrOp::SetBounded => {
            // 1-based store; guarded so an out-of-range write is a no-op. The bounded form also
            // checks `idx <= len`. (A guarded no-op is expressed as storing to slot 0 only when in
            // range via a clamped index, then restoring... simpler: clamp the index to 1 when out of
            // range would corrupt slot 0 — instead emit a conditional branch around the store.)
            let baseh = coerce(func, out, args[0] as VReg, MTy::I64);
            let base = handle_to_ptr(func, out, baseh);
            let idx = coerce(func, out, args[1] as VReg, MTy::I64);
            let val_reg = if matches!(op, hir::ArrOp::SetBounded) { args[3] } else { args[2] };
            let one = const_i64(func, out, 1);
            let lo_ok = func.new_reg(MTy::I8);
            out.push(MInst::Cmp { dst: lo_ok, pred: MCmp::GeS, ty: MTy::I64, a: idx, b: one });
            let inb = match (op, args.get(2)) {
                (hir::ArrOp::SetBounded, Some(&len_reg)) => {
                    let len = coerce(func, out, len_reg as VReg, MTy::I64);
                    let hi_ok = func.new_reg(MTy::I8);
                    out.push(MInst::Cmp { dst: hi_ok, pred: MCmp::LeS, ty: MTy::I64, a: idx, b: len });
                    let and = func.new_reg(MTy::I8);
                    out.push(MInst::Bin { dst: and, op: MBin::And, ty: MTy::I8, a: lo_ok, b: hi_ok });
                    and
                }
                _ => lo_ok,
            };
            // save the current slot-0 value, write to slot 0 when out of range, restore it.
            // This avoids a CFG split in the lowering (which emits into a single instruction list).
            let zidx = zero_reg(func, out);
            let save_addr = func.new_reg(MTy::Ptr);
            out.push(MInst::Gep { dst: save_addr, base, idx: zidx, scale: 4 });
            let saved = func.new_reg(MTy::I32);
            out.push(MInst::Load { dst: saved, ty: MTy::I32, addr: save_addr });
            // safe index: idx when in range, else 1 (slot 0)
            let safe_idx = func.new_reg(MTy::I64);
            out.push(MInst::Select { dst: safe_idx, ty: MTy::I64, cond: inb, a: idx, b: one });
            let i0 = func.new_reg(MTy::I64);
            out.push(MInst::Bin { dst: i0, op: MBin::Sub, ty: MTy::I64, a: safe_idx, b: one });
            let addr = func.new_reg(MTy::Ptr);
            out.push(MInst::Gep { dst: addr, base, idx: i0, scale: 4 });
            let v32 = coerce(func, out, val_reg as VReg, MTy::I32);
            let store_val = func.new_reg(MTy::I32);
            out.push(MInst::Select { dst: store_val, ty: MTy::I32, cond: inb, a: v32, b: saved });
            out.push(MInst::Store { ty: MTy::I32, addr, val: store_val });
        }
        hir::ArrOp::Sum => {
            // The legacy native lowering also cannot know the extent of a shape-less flat array
            // block and yields 0 (see ssa_native::emit_arrop); match that documented behavior.
            let d = dst_reg(func, r, MTy::I64);
            let zero = func.new_reg(MTy::I64);
            out.push(MInst::Const { dst: zero, ty: MTy::I64, val: 0 });
            out.push(MInst::Copy { dst: d, src: zero });
        }
        hir::ArrOp::Bcast(_) => {
            return Err(String::from("mir: ArrOp::Bcast not yet lowered"));
        }
    }
    Ok(())
}

fn lower_builtin(
    func: &mut MFunc,
    out: &mut Vec<MInst>,
    r: VReg,
    b: hir::B,
    args: &[hir::Reg],
    f: &hir::Func,
) -> Result<(), String> {
    use hir::B;
    let a64 = |func: &mut MFunc, out: &mut Vec<MInst>, x: hir::Reg| -> VReg {
        let v = x as VReg;
        match func.ty_of(v) {
            Some(MTy::I64) => v,
            Some(t) => { let d = func.new_reg(MTy::I64); out.push(MInst::Cast { dst: d, from: t, to: MTy::I64, src: v }); d }
            None => v,
        }
    };
    let _ = f;
    match b {
        B::Append => {
            let lst = a64(func, out, args[0]);
            let v = a64(func, out, args[1]);
            let __t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(__t), callee: Callee::Runtime(Rt::ListPush), args: alloc::vec![lst, v] });
            store_into(func, out, r, __t, MTy::I64);
        }
        B::Str => {
            let v = a64(func, out, args[0]);
            let __t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(__t), callee: Callee::Runtime(Rt::IntToStr), args: alloc::vec![v] });
            store_into(func, out, r, __t, MTy::I64);
        }
        B::StrToInt => {
            let s = a64(func, out, args[0]);
            let __t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(__t), callee: Callee::Runtime(Rt::StrToInt), args: alloc::vec![s] });
            store_into(func, out, r, __t, MTy::I64);
        }
        B::Abs => {
            let v = a64(func, out, args[0]);
            let __t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(__t), callee: Callee::Runtime(Rt::Abs), args: alloc::vec![v] });
            store_into(func, out, r, __t, MTy::I64);
        }
        B::Min => {
            let a = a64(func, out, args[0]);
            let bv = a64(func, out, args[1]);
            let lt = func.new_reg(MTy::I8);
            out.push(MInst::Cmp { dst: lt, pred: MCmp::LtS, ty: MTy::I64, a, b: bv });
            let d = dst_reg(func, r, MTy::I64);
            out.push(MInst::Select { dst: d, ty: MTy::I64, cond: lt, a, b: bv });
        }
        B::Sum => {
            let l = a64(func, out, args[0]);
            let __t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(__t), callee: Callee::Runtime(Rt::ListSum), args: alloc::vec![l] });
            store_into(func, out, r, __t, MTy::I64);
        }
        B::Reversed => {
            let l = a64(func, out, args[0]);
            let __t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(__t), callee: Callee::Runtime(Rt::ListReversed), args: alloc::vec![l] });
            store_into(func, out, r, __t, MTy::I64);
        }
        B::Sorted => {
            let l = a64(func, out, args[0]);
            let __t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(__t), callee: Callee::Runtime(Rt::ListSorted), args: alloc::vec![l] });
            store_into(func, out, r, __t, MTy::I64);
        }
        B::Contains => {
            let l = a64(func, out, args[0]);
            let v = a64(func, out, args[1]);
            let __t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(__t), callee: Callee::Runtime(Rt::ListContains), args: alloc::vec![l, v] });
            store_into(func, out, r, __t, MTy::I64);
        }
        B::IndexOf => {
            let l = a64(func, out, args[0]);
            let v = a64(func, out, args[1]);
            let __t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(__t), callee: Callee::Runtime(Rt::ListIndexOf), args: alloc::vec![l, v] });
            store_into(func, out, r, __t, MTy::I64);
        }
        B::Range => {
            // (start, end) -> step 1
            let a = a64(func, out, args[0]);
            let bv = a64(func, out, args[1]);
            let one = const_i64(func, out, 1);
            let __t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(__t), callee: Callee::Runtime(Rt::ListRange), args: alloc::vec![a, bv, one] });
            store_into(func, out, r, __t, MTy::I64);
        }
        B::Range1 => {
            // (end) -> 0..end
            let zero = const_i64(func, out, 0);
            let bv = a64(func, out, args[0]);
            let one = const_i64(func, out, 1);
            let __t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(__t), callee: Callee::Runtime(Rt::ListRange), args: alloc::vec![zero, bv, one] });
            store_into(func, out, r, __t, MTy::I64);
        }
        B::Enumerate => {
            let l = a64(func, out, args[0]);
            let __t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(__t), callee: Callee::Runtime(Rt::ListEnumerate), args: alloc::vec![l] });
            store_into(func, out, r, __t, MTy::I64);
        }
        B::Zip => {
            let a = a64(func, out, args[0]);
            let b2 = a64(func, out, args[1]);
            let __t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(__t), callee: Callee::Runtime(Rt::ListZip), args: alloc::vec![a, b2] });
            store_into(func, out, r, __t, MTy::I64);
        }
        B::Pow => {
            let a = a64(func, out, args[0]);
            let bv = a64(func, out, args[1]);
            let __t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(__t), callee: Callee::Runtime(Rt::Pow), args: alloc::vec![a, bv] });
            store_into(func, out, r, __t, MTy::I64);
        }
        B::Max => {
            let a = a64(func, out, args[0]);
            let bv = a64(func, out, args[1]);
            let gt = func.new_reg(MTy::I8);
            out.push(MInst::Cmp { dst: gt, pred: MCmp::GtS, ty: MTy::I64, a, b: bv });
            let d = dst_reg(func, r, MTy::I64);
            out.push(MInst::Select { dst: d, ty: MTy::I64, cond: gt, a, b: bv });
        }
        other => {
            return Err(format!("mir: builtin {:?} not yet lowered", other));
        }
    }
    Ok(())
}

/// Build the generator twin of `f`: same blocks/registers, an extra trailing `Ty::I64` parameter
/// (the collector list), and every `Yield(v)` replaced by a `ListPush(col, v)`.
fn make_gen_twin(f: &hir::Func, new_idx: u16) -> hir::Func {
    let mut g = f.clone();
    g.name = format!("{}__gen_{}", f.name, new_idx);
    let col = g.types.len() as hir::Reg;
    g.types.push(hir::Ty::I64);
    if let Some(b0) = g.blocks.first_mut() {
        b0.params.push(col);
    }
    for b in &mut g.blocks {
        let mut out: Vec<hir::Inst> = Vec::with_capacity(b.insts.len());
        for ins in &b.insts {
            match ins {
                hir::Inst::Yield(v) => {
                    let tmp = g.types.len() as hir::Reg;
                    g.types.push(hir::Ty::I64);
                    out.push(hir::Inst::Builtin(tmp, hir::B::Append, alloc::vec![col, *v]));
                    // The builtin Append returns the (possibly grown) list; assign it back so the
                    // collector list stays current across pushes.
                    out.push(hir::Inst::Copy(col, tmp));
                }
                other => out.push(other.clone()),
            }
        }
        b.insts = out;
    }
    g
}

/// A zero constant register (i64).
fn zero_reg(func: &mut MFunc, out: &mut Vec<MInst>) -> VReg {
    let z = func.new_reg(MTy::I64);
    out.push(MInst::Const { dst: z, ty: MTy::I64, val: 0 });
    z
}
