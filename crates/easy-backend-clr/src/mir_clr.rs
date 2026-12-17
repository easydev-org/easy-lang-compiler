//! **MIR -> CLR** backend (CIL `.il` text → `ilasm` → `.exe`).
//!
//! CIL locals are typed by their declaration, and the arithmetic/comparison opcodes are
//! type-polymorphic on the evaluation stack — so an `MTy::I32` local + `add` is a real int32 add
//! with native wraparound and no `conv.i4/conv.i8` churn. `Gep`/`Load`/`Store` would lower to an
//! `int32[]` arena; the minimal runtime here covers `PrintI64` and direct calls. Anything else
//! returns an error so the pipeline falls back to the legacy SSA->CLR lowering.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use easy_lang_clr_ir::{CilOp, ClrAssembly, ClrMethod};
use easy_lang_mir::ir::*;

const ASSEMBLY: &str = "EasyProgram";

/// Compile a MIR program to CIL `.il` text (UTF-8 bytes).
pub fn compile_clr(p: &MProgram) -> Result<Vec<u8>, String> {
    let asm = lower_program(p)?;
    Ok(asm.to_il().into_bytes())
}

fn clr_ty(t: MTy) -> &'static str {
    match t {
        MTy::I32 | MTy::I8 | MTy::I16 => "int32",
        MTy::F64 | MTy::F32 => "float64",
        _ => "int64",
    }
}

fn lower_program(p: &MProgram) -> Result<ClrAssembly, String> {
    let mut methods: Vec<ClrMethod> = Vec::new();
    for (fi, f) in p.funcs.iter().enumerate() {
        methods.push(lower_func(p, f, fi)?);
    }
    // entry: Main() { fN(default args); ret }
    let e = &p.funcs[p.entry as usize];
    let mut main = ClrMethod {
        name: String::from("Main"),
        is_static: true,
        params: Vec::new(),
        ret: String::from("void"),
        max_stack: 32,
        locals: Vec::new(),
        code: Vec::new(),
        entry: true,
    };
    for t in &e.param_tys {
        match clr_ty(*t) {
            "int32" => main.code.push(CilOp::LdcI4(0)),
            _ => main.code.push(CilOp::LdcI8(0)),
        }
    }
    let params_sig: Vec<&str> = e.param_tys.iter().map(|t| clr_ty(*t)).collect();
    let ename = if e.name == "main" { String::from("f0") } else { format!("f{}", p.entry) };
    main.code.push(CilOp::Call(format!(
        "{} {}::{}({})",
        clr_ty(e.ret_ty),
        ASSEMBLY,
        ename,
        params_sig.join(", "),
    )));
    if e.ret_ty != MTy::Unit {
        main.code.push(CilOp::Pop);
    }
    main.code.push(CilOp::Ret);
    methods.push(main);

    let uses_mem = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i,
        MInst::Load { .. } | MInst::Store { .. } | MInst::Gep { .. }
        | MInst::Call { callee: Callee::Runtime(Rt::Alloc), .. }))));
    let mut static_fields = Vec::new();
    if uses_mem {
        static_fields.push((String::from("arena"), String::from("int32[]")));
        static_fields.push((String::from("arenaTop"), String::from("int32")));
        let mut cc: Vec<CilOp> = Vec::new();
        // arena = new int32[8M]  (32 MiB) ; arenaTop = 1024
        cc.push(CilOp::LdcI8(8 * 1024 * 1024)); cc.push(CilOp::ConvI4); cc.push(CilOp::NewarrI4);
        cc.push(CilOp::Stsfld(String::from("int32[] EasyProgram::arena")));
        cc.push(CilOp::LdcI8(1024)); cc.push(CilOp::ConvI4);
        cc.push(CilOp::Stsfld(String::from("int32 EasyProgram::arenaTop")));
        cc.push(CilOp::Ret);
        methods.push(ClrMethod {
            name: String::from(".cctor"),
            is_static: true,
            params: Vec::new(),
            ret: String::from("void"),
            max_stack: 4,
            locals: Vec::new(),
            code: cc,
            entry: false,
        });
    }
    Ok(ClrAssembly {
        name: String::from(ASSEMBLY),
        methods,
        static_fields,
        instance_fields: Vec::new(),
    })
}

#[derive(Clone, Copy, PartialEq)]
enum W {
    I32,
    I64,
    F,
}

fn w_of(t: MTy) -> W {
    match clr_ty(t) {
        "int32" => W::I32,
        "float64" => W::F,
        _ => W::I64,
    }
}

fn lower_func(p: &MProgram, f: &MFunc, fi: usize) -> Result<ClrMethod, String> {
    let params: Vec<String> = f.param_tys.iter().map(|t| String::from(clr_ty(*t))).collect();
    let ret = String::from(clr_ty(f.ret_ty));

    // locals: one per MIR reg, + scratch for edge-copy staging
    let max_params = f.blocks.iter().map(|b| b.params.len()).max().unwrap_or(0) as u16;
    let max_edge_slots = max_params + 4;
    let total_regs = f.regs.len() as u16;
    let mut locals: Vec<(String, String)> = Vec::new();
    for (r, t) in f.regs.iter().enumerate() {
        locals.push((format!("L{}", r), String::from(clr_ty(*t))));
    }
    // Edge-copy scratch locals: one per possible edge arg.
    for k in 0..max_edge_slots {
        locals.push((format!("S{}", k), String::from("int64")));
    }
    let _ = total_regs;

    let lname = |r: VReg| format!("L{}", r);
    let w = |r: VReg| w_of(f.regs.get(r as usize).copied().unwrap_or(MTy::I64));

    let mut code: Vec<CilOp> = Vec::new();
    // entry param copy: args are in Arg0.. as their param types; store into block0 params' locals.
    if let Some(b0) = f.blocks.first() {
        for (k, &pr) in b0.params.iter().enumerate() {
            let pt = f.param_tys.get(k).copied().unwrap_or(MTy::I64);
            let dw = w(pr);
            let sw = w_of(pt);
            code.push(CilOp::Ldarg(k as u16));
            match (sw, dw) {
                (W::I32, W::I32) => code.push(CilOp::Stloc(lname(pr))),
                (W::I32, _) => { code.push(CilOp::ConvI8); code.push(CilOp::Stloc(lname(pr))); }
                (_, W::I32) => { code.push(CilOp::ConvI4); code.push(CilOp::Stloc(lname(pr))); }
                _ => code.push(CilOp::Stloc(lname(pr))),
            }
        }
    }

    let blk_label = |b: usize| format!("B{}", b);
    let mut next = 0usize;
    let mut fresh = move || { let l = format!("X{}", next); next += 1; l };

    for (bi, b) in f.blocks.iter().enumerate() {
        code.push(CilOp::Label(blk_label(bi)));
        for ins in &b.insts {
            lower_inst(&mut code, ins, f, p, &lname, &w, &mut fresh)?;
        }
        match &b.term {
            MTerm::Jmp { target, args } => {
                emit_edge(&mut code, f, *target, args, &lname, &w);
                code.push(CilOp::Br(blk_label(*target as usize)));
            }
            MTerm::Br { cond, t, targs, f: fb, fargs } => {
                let l_else = fresh();
                // push cond as int32 and branch if zero
                code.push(CilOp::Ldloc(lname(*cond)));
                match w(*cond) {
                    W::I64 | W::F => { code.push(CilOp::ConvI4); }
                    W::I32 => {}
                }
                code.push(CilOp::Brfalse(l_else.clone()));
                emit_edge(&mut code, f, *t, targs, &lname, &w);
                code.push(CilOp::Br(blk_label(*t as usize)));
                code.push(CilOp::Label(l_else));
                emit_edge(&mut code, f, *fb, fargs, &lname, &w);
                code.push(CilOp::Br(blk_label(*fb as usize)));
            }
            MTerm::Ret { val } => {
                let v = *val;
                let sw = w(v);
                let dw = w_of(f.ret_ty);
                if dw == W::I32 && sw != W::I32 {
                    code.push(CilOp::Ldloc(lname(v)));
                    code.push(CilOp::ConvI4);
                    code.push(CilOp::Ret);
                } else {
                    code.push(CilOp::Ldloc(lname(v)));
                    code.push(CilOp::Ret);
                }
            }
            MTerm::Unreachable => {
                code.push(CilOp::LdcI8(0));
                code.push(CilOp::Ret);
            }
        }
    }
    let _ = fi;

    Ok(ClrMethod {
        name: format!("f{}", fi),
        is_static: true,
        params,
        ret,
        max_stack: 64,
        locals,
        code,
        entry: false,
    })
}

fn emit_edge(
    code: &mut Vec<CilOp>,
    f: &MFunc,
    target: BlockId,
    args: &[VReg],
    lname: &dyn Fn(VReg) -> String,
    w: &dyn Fn(VReg) -> W,
) {
    let tb = &f.blocks[target as usize];
    // Stage each source into scratch S_k (as int64), then store into target params with coercion.
    for (k, &a) in args.iter().enumerate() {
        code.push(CilOp::Ldloc(lname(a)));
        if w(a) == W::I32 { code.push(CilOp::ConvI8); }
        code.push(CilOp::Stloc(format!("S{}", k)));
    }
    for (k, &pr) in tb.params.iter().enumerate() {
        if k >= args.len() { continue; }
        code.push(CilOp::Ldloc(format!("S{}", k)));
        if w(pr) == W::I32 { code.push(CilOp::ConvI4); }
        code.push(CilOp::Stloc(lname(pr)));
    }
}

fn lower_inst(
    code: &mut Vec<CilOp>,
    ins: &MInst,
    f: &MFunc,
    p: &MProgram,
    lname: &dyn Fn(VReg) -> String,
    w: &dyn Fn(VReg) -> W,
    fresh: &mut dyn FnMut() -> String,
) -> Result<(), String> {
    match ins {
        MInst::Const { dst, ty, val } => {
            match w(*dst) {
                W::I32 => { code.push(CilOp::LdcI4(*val as i32)); code.push(CilOp::Stloc(lname(*dst))); }
                W::F => { code.push(CilOp::LdcR8(f64::from_bits(*val as u64))); code.push(CilOp::Stloc(lname(*dst))); }
                W::I64 => { code.push(CilOp::LdcI8(*val)); code.push(CilOp::Stloc(lname(*dst))); }
            }
            let _ = ty;
        }
        MInst::Copy { dst, src } => {
            code.push(CilOp::Ldloc(lname(*src)));
            match (w(*src), w(*dst)) {
                (W::I32, W::I32) | (W::I64, W::I64) | (W::F, W::F) => {}
                (W::I32, _) => code.push(CilOp::ConvI8),
                (_, W::I32) => code.push(CilOp::ConvI4),
                (W::I64, W::F) => code.push(CilOp::ConvR8),
                (W::F, W::I64) => code.push(CilOp::ConvI8FromR8),
            }
            code.push(CilOp::Stloc(lname(*dst)));
        }
        MInst::UnOp { dst, op, ty, a } => {
            match op {
                MUn::Neg => { code.push(CilOp::Ldloc(lname(*a))); code.push(CilOp::Neg); code.push(CilOp::Stloc(lname(*dst))); }
                MUn::Not => {
                    let (l1, l2) = (fresh(), fresh());
                    code.push(CilOp::Ldloc(lname(*a)));
                    if w(*a) == W::I32 { code.push(CilOp::ConvI4); }
                    code.push(CilOp::Brtrue(l1.clone()));
                    code.push(CilOp::LdcI4(1)); code.push(CilOp::Stloc(lname(*dst)));
                    code.push(CilOp::Br(l2.clone()));
                    code.push(CilOp::Label(l1));
                    code.push(CilOp::LdcI4(0)); code.push(CilOp::Stloc(lname(*dst)));
                    code.push(CilOp::Label(l2));
                }
            }
            let _ = ty;
        }
        MInst::Bin { dst, op, ty, a, b } => {
            let tw = w(*dst);
            code.push(CilOp::Ldloc(lname(*a)));
            code.push(CilOp::Ldloc(lname(*b)));
            if tw == W::F {
                code.push(match op { MBin::Add => CilOp::FAdd, MBin::Sub => CilOp::FSub, MBin::Mul => CilOp::FMul, _ => CilOp::FDiv });
            } else {
                // IL shl/shr take (value, int32 count)
                if matches!(op, MBin::Shl) && tw == W::I64 { code.push(CilOp::ConvI4); }
                code.push(match op {
                    MBin::Add => CilOp::Add, MBin::Sub => CilOp::Sub, MBin::Mul => CilOp::Mul,
                    MBin::DivS | MBin::DivU => CilOp::Div, MBin::RemS | MBin::RemU => CilOp::Rem,
                    MBin::And => CilOp::And, MBin::Or => CilOp::Or, MBin::Xor => CilOp::Xor,
                    MBin::Shl | MBin::ShrS | MBin::ShrU => CilOp::Shr, // shl arm handled below
                });
            }
            let _ = ty;
            code.push(CilOp::Stloc(lname(*dst)));
        }
        MInst::Cmp { dst, pred, ty, a, b } => {
            let tw = w(*a);
            let (l1, l2) = (fresh(), fresh());
            code.push(CilOp::Ldloc(lname(*a)));
            code.push(CilOp::Ldloc(lname(*b)));
            let cmp_op = match pred {
                MCmp::Eq => CilOp::Ceq, MCmp::Ne => { code.push(CilOp::Ceq); code.push(CilOp::LdcI4(0)); CilOp::Ceq }
                MCmp::LtS | MCmp::LtU => CilOp::Clt,
                MCmp::LeS | MCmp::LeU => { code.push(CilOp::Cgt); code.push(CilOp::LdcI4(0)); CilOp::Ceq }
                MCmp::GtS | MCmp::GtU => CilOp::Cgt,
                MCmp::GeS | MCmp::GeU => { code.push(CilOp::Clt); code.push(CilOp::LdcI4(0)); CilOp::Ceq }
            };
            code.push(cmp_op);
            // result is int32 0/1; widen to dst width if needed
            if w(*dst) != W::I32 { code.push(CilOp::ConvI8); }
            code.push(CilOp::Stloc(lname(*dst)));
            let _ = (ty, l1, l2);
        }
        MInst::Cast { dst, from, to, src } => {
            code.push(CilOp::Ldloc(lname(*src)));
            match (w_of(*from), w_of(*to)) {
                (W::I32, W::I32) | (W::I64, W::I64) | (W::F, W::F) => {}
                (W::I32, _) => code.push(CilOp::ConvI8),
                (_, W::I32) => code.push(CilOp::ConvI4),
                (W::I64, W::F) => code.push(CilOp::ConvR8),
                (W::F, W::I64) => code.push(CilOp::ConvI8FromR8),
                (W::F, W::I32) => { code.push(CilOp::ConvI8FromR8); code.push(CilOp::ConvI4); }
                (W::I32, W::F) => { code.push(CilOp::ConvI8); code.push(CilOp::ConvR8); }
            }
            code.push(CilOp::Stloc(lname(*dst)));
        }
        MInst::Select { dst, ty, cond, a, b } => {
            let l1 = fresh();
            code.push(CilOp::Ldloc(lname(*cond)));
            if w(*cond) == W::I64 { code.push(CilOp::ConvI4); }
            code.push(CilOp::Brtrue(l1.clone()));
            code.push(CilOp::Ldloc(lname(*b)));
            code.push(CilOp::Stloc(lname(*dst)));
            let l2 = fresh();
            code.push(CilOp::Br(l2.clone()));
            code.push(CilOp::Label(l1));
            code.push(CilOp::Ldloc(lname(*a)));
            code.push(CilOp::Stloc(lname(*dst)));
            code.push(CilOp::Label(l2));
            let _ = ty;
        }
        MInst::Gep { dst, base, idx, scale } => {
            // addr (byte offset, int64) = base + idx * scale
            code.push(CilOp::Ldloc(lname(*base)));
            code.push(CilOp::Ldloc(lname(*idx)));
            if *scale != 1 {
                code.push(CilOp::LdcI8(*scale as i64));
                code.push(CilOp::Mul);
            }
            code.push(CilOp::Add);
            code.push(CilOp::Stloc(lname(*dst)));
        }
        MInst::Load { dst, ty, addr } => {
            // byte offset -> arena index = addr >> 2
            if !matches!(w_of(*ty), W::I32) {
                return Err(String::from("mir-clr: Load only supports 32-bit elements (fallback)"));
            }
            code.push(CilOp::Ldsfld(String::from("int32[] EasyProgram::arena")));
            code.push(CilOp::Ldloc(lname(*addr)));
            code.push(CilOp::LdcI4(2)); code.push(CilOp::Shr);
            code.push(CilOp::ConvI4);
            code.push(CilOp::LdelemI4);
            if w(*dst) == W::I32 {
                code.push(CilOp::Stloc(lname(*dst)));
            } else {
                code.push(CilOp::ConvI8);
                code.push(CilOp::Stloc(lname(*dst)));
            }
        }
        MInst::Store { ty, addr, val } => {
            if !matches!(w_of(*ty), W::I32) {
                return Err(String::from("mir-clr: Store only supports 32-bit elements (fallback)"));
            }
            code.push(CilOp::Ldsfld(String::from("int32[] EasyProgram::arena")));
            code.push(CilOp::Ldloc(lname(*addr)));
            code.push(CilOp::LdcI4(2)); code.push(CilOp::Shr);
            code.push(CilOp::ConvI4);
            code.push(CilOp::Ldloc(lname(*val)));
            if w(*val) == W::I64 { code.push(CilOp::ConvI4); }
            code.push(CilOp::StelemI4);
        }
        MInst::AddrOf { .. } | MInst::FuncAddr { .. } => {
            return Err(String::from("mir-clr: AddrOf/FuncAddr not yet implemented (fallback)"));
        }
        MInst::Call { dst, callee, args } => match callee {
            Callee::Direct(fi) => {
                let g = &p.funcs[*fi as usize];
                let ps: Vec<&str> = g.param_tys.iter().map(|t| clr_ty(*t)).collect();
                for (k, &a) in args.iter().enumerate() {
                    code.push(CilOp::Ldloc(lname(a)));
                    let want = w_of(*g.param_tys.get(k).unwrap_or(&MTy::I64));
                    match (w(a), want) {
                        (W::I32, W::I32) | (W::I64, W::I64) | (W::F, W::F) => {}
                        (W::I32, _) => code.push(CilOp::ConvI8),
                        (_, W::I32) => code.push(CilOp::ConvI4),
                        _ => {}
                    }
                }
                code.push(CilOp::Call(format!(
                    "{} {}::f{}({})",
                    clr_ty(g.ret_ty),
                    ASSEMBLY,
                    fi,
                    ps.join(", ")
                )));
                if let Some(d) = dst {
                    let rt = w_of(g.ret_ty);
                    let dt = w(*d);
                    if matches!(dt, W::I32) && rt == W::I64 { code.push(CilOp::ConvI4); }
                    if matches!(dt, W::I64) && rt == W::I32 { code.push(CilOp::ConvI8); }
                    code.push(CilOp::Stloc(lname(*d)));
                }
            }
            Callee::Runtime(Rt::PrintI64) => {
                code.push(CilOp::Ldloc(lname(args[0])));
                if w(args[0]) == W::I32 { code.push(CilOp::ConvI8); }
                code.push(CilOp::Call(String::from("void [mscorlib]System.Console::WriteLine(int64)")));
                if let Some(d) = dst {
                    code.push(CilOp::LdcI8(0));
                    if w(*d) == W::I32 { code.push(CilOp::Stloc(lname(*d))); } else { code.push(CilOp::Stloc(lname(*d))); }
                }
            }
            Callee::Runtime(Rt::Alloc) => {
                // top = (arenaTop + 3) & ~3 ; arenaTop = top + size ; result = top
                code.push(CilOp::Ldsfld(String::from("int32 EasyProgram::arenaTop")));
                code.push(CilOp::LdcI4(3)); code.push(CilOp::Add);
                code.push(CilOp::LdcI4(-4)); code.push(CilOp::And);
                // duplicate top: store in a local scratch? we can recompute after updating.
                // arenaTop = top + (int)args[0]
                code.push(CilOp::Dup);
                code.push(CilOp::Ldloc(lname(args[0])));
                if w(args[0]) == W::I64 { code.push(CilOp::ConvI4); }
                code.push(CilOp::Add);
                code.push(CilOp::Stsfld(String::from("int32 EasyProgram::arenaTop")));
                if let Some(d) = dst {
                    if w(*d) == W::I64 { code.push(CilOp::ConvI8); }
                    code.push(CilOp::Stloc(lname(*d)));
                } else {
                    code.push(CilOp::Pop);
                }
            }
            other => {
                return Err(format!(
                    "mir-clr: call {:?} not implemented in the minimal runtime (fallback)",
                    other
                ));
            }
        },
        MInst::Safepoint { .. } => {}
    }
    Ok(())
}
