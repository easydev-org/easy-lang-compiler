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
    lower_program_inner(p, true)
}

/// Lower to MIR **without** resolving/linking runtime symbols. A backend that wants to override a
/// portable `std/…` foreign symbol (e.g. CLR's LINQ implementation of `std/list/sum`) lowers with
/// this entry and performs the symbol resolution/rtlib linking itself (see `rtlib`).
pub fn lower_program_unlinked(p: &hir::Program) -> Result<MProgram, String> {
    lower_program_inner(p, false)
}

fn lower_program_inner(p: &hir::Program, link: bool) -> Result<MProgram, String> {
    let mut globals: Vec<Global> = Vec::new();
    // Precompute each HIR function's MIR signature (param types + return type) so calls can resolve
    // their callee's width even for forward references.
    let sigs: Vec<(Vec<MTy>, MTy)> = p.funcs.iter().map(hir_sig).collect();
    // Program-wide field layout: union of all record/object field names, in first-seen order.
    let mut field_index: alloc::vec::Vec<String> = Vec::new();
    // Hidden runtime metadata fields (`__class`, `__types`, `__t0`...) are not part of the
    // host-visible field table (`MProgram::fields`). Place them AFTER all visible fields so the
    // visible field table's indices match the actual word offsets used by `Gep` (backends map
    // those offsets back to field names via `MProgram::fields`).
    let is_hidden = |n: &str| matches!(n, "__class" | "__types" | "__t0" | "__t1" | "__t2");
    for pass in 0..2 {
        for f in &p.funcs {
            for b in &f.blocks {
                for ins in &b.insts {
                    let mut add = |n: &str| { if is_hidden(n) == (pass == 1) { push_field(&mut field_index, n); } };
                    match ins {
                        hir::Inst::NewRec(_, fs) => for (n, _) in fs { add(n); },
                        hir::Inst::FieldGet(_, _, n) | hir::Inst::FieldSet(_, _, n, _) => add(n),
                        hir::Inst::NewObj(_, fs) => for n in fs { add(n); },
                        hir::Inst::ObjGet(_, _, n) | hir::Inst::ObjSet(_, n, _) => add(n),
                        _ => {}
                    }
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
        let ls = list_set_for(p, f);
        let mf = lower_func(f, p, &mut globals, &field_index, &all_sigs, &all_fnames, &gen_twins, &ls)?;
        funcs.push(mf);
    }
    for ex in &extra_funcs {
        let ls = list_set_for(p, ex);
        let mf = lower_func(ex, p, &mut globals, &field_index, &all_sigs, &all_fnames, &gen_twins, &ls)?;
        funcs.push(mf);
    }
    let entry = p.funcs.iter().position(|f| f.name == "main").unwrap_or(0) as FuncId;
    // Export table: source-level `export fn` markers become `(name, index)` entries. `main` is
    // always the default entry; exports are additional foreign-callable functions.
    let mut exports: Vec<(String, FuncId)> = Vec::new();
    for (i, f) in p.funcs.iter().enumerate() {
        if f.is_export || p.exports.iter().any(|n| n == &f.name) {
            let name = p.exports.iter().find(|n| **n == f.name).cloned().unwrap_or_else(|| f.name.clone());
            exports.push((name, i as FuncId));
        }
    }
    // Memory-operation metadata: every Store into an `Alloc`-derived object/record/collection
    // block and every Load from one is known aligned (8 bytes) and non-trapping (the address came
    // from `Alloc` or `AddrOf`); string literals are read-only. This gives native/Cranelift and any
    // future LLVM backend alias/alignment facts instead of an unannotated `load/store`.
    let mut mem_info: alloc::collections::BTreeMap<(u16, u32, u32), MemInfo> = alloc::collections::BTreeMap::new();
    for (fi, f) in funcs.iter().enumerate() {
        // Track registers whose address is known to come from an allocator/global pointer:
        //   ptr = Cast(I64->Ptr)(raw) where raw = Call(Rt::Alloc) or Ptr from AddrOf
        let mut safe_ptr: alloc::collections::BTreeSet<VReg> = alloc::collections::BTreeSet::new();
        for b in &f.blocks {
            for ins in &b.insts {
                match ins {
                    MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::Alloc), .. } => { safe_ptr.insert(*d); }
                    MInst::AddrOf { dst, .. } => { safe_ptr.insert(*dst); }
                    MInst::Cast { dst, from: MTy::I64, to: MTy::Ptr, src } => { if safe_ptr.contains(src) { safe_ptr.insert(*dst); } }
                    MInst::Gep { dst, base, .. } => { if safe_ptr.contains(base) { safe_ptr.insert(*dst); } }
                    _ => {}
                }
            }
        }
        for (bi, b) in f.blocks.iter().enumerate() {
            for (ii, ins) in b.insts.iter().enumerate() {
                match ins {
                    MInst::Load { addr, .. } => {
                        if safe_ptr.contains(addr) {
                            mem_info.insert((fi as u16, bi as u32, ii as u32), MemInfo { align: 8, noalias: true, readonly: false, nonnull: true, invariant: false });
                        }
                    }
                    MInst::Store { addr, .. } => {
                        if safe_ptr.contains(addr) {
                            mem_info.insert((fi as u16, bi as u32, ii as u32), MemInfo { align: 8, noalias: false, readonly: false, nonnull: true, invariant: false });
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    // Global constants (string literals) are read-only: annotate loads from `AddrOf` directly.
    for (fi, f) in funcs.iter().enumerate() {
        let mut global_refs: alloc::collections::BTreeSet<VReg> = alloc::collections::BTreeSet::new();
        for b in &f.blocks {
            for ins in &b.insts {
                if let MInst::AddrOf { dst, .. } = ins { global_refs.insert(*dst); }
            }
        }
        for (bi, b) in f.blocks.iter().enumerate() {
            for (ii, ins) in b.insts.iter().enumerate() {
                if let MInst::Load { addr, .. } = ins {
                    if global_refs.contains(addr) {
                        mem_info.insert((fi as u16, bi as u32, ii as u32), MemInfo { align: 1, noalias: false, readonly: true, nonnull: true, invariant: true });
                    }
                }
            }
        }
    }
    let mut prog = MProgram {
        globals, funcs, entry, exports,
        // Hidden runtime metadata fields (`__class` tag, Dart reified type-argument slots) are
        // not part of the host-visible record field table.
        fields: field_index.iter().filter(|f| !matches!(f.as_str(), "__class" | "__types" | "__t0" | "__t1" | "__t2")).cloned().collect(),
        types: p.types.clone(),
        extern_sigs: p.extern_sigs.clone(),
        memory: p.memory,
        reg_notes: {
            // Propagate semantic parameter types (IR `Func::param_types`) into per-function
            // register notes (`agg:<Type>`) so backends can lower by-value aggregate params
            // even when the callee never field-accesses them. Also derive automatic field-level
            // notes for `FieldGet`/`FieldSet`/`ObjGet`/`ObjSet` on typed records: the address
            // register of the lowered Gep/Load/Store receives `field:<Type>.<field>:<llvmty>`.
            let mut rn: alloc::collections::BTreeMap<u16, alloc::collections::BTreeMap<u32, String>> = alloc::collections::BTreeMap::new();
            let type_names: alloc::vec::Vec<String> = p.types.iter().map(|t| t.name.clone()).collect();
            for (fi, f) in p.funcs.iter().enumerate() {
                let mut m: alloc::collections::BTreeMap<u32, String> = alloc::collections::BTreeMap::new();
                if let Some(b0) = f.blocks.first() {
                    for (k, &pr) in b0.params.iter().enumerate() {
                        if let Some(t) = f.param_types.get(k) {
                            if !t.is_empty() { m.insert(pr as u32, alloc::format!("agg:{}", t)); }
                        }
                    }
                }
                // Automatic field notes: for each lowered FieldGet/FieldSet/ObjGet/ObjSet whose
                // record operand is a parameter noted `agg:T` (or a local agg:T register), annotate
                // the address register used by the following Gep with the field's LLVM type.
                let agg_of = |reg: u32| -> Option<String> {
                    if let Some(n) = m.get(&reg) { return n.strip_prefix("agg:").map(String::from); }
                    if let Some(t) = f.param_types.iter().enumerate().find(|(k, _)| b0_param(f, *k) == Some(reg)).and_then(|(_, t)| if t.is_empty() { None } else { Some(t.clone()) }) { return Some(t); }
                    None
                };
                let _ = agg_of;
                for b in &f.blocks {
                    for ins in &b.insts {
                        let (rec, field, load, val) = match ins {
                            hir::Inst::FieldGet(_, rec, n) | hir::Inst::ObjGet(_, rec, n) => (*rec, n, true, 0u32),
                            hir::Inst::FieldSet(_, rec, n, v) => (*rec, n, false, *v as u32),
                            hir::Inst::ObjSet(obj, n, v) => (*obj, n, false, *v as u32),
                            _ => continue,
                        };
                        // Find the record's aggregate type: parameter/register note or the unique
                        // named type whose declared fields include `field`.
                        let mut tname: Option<String> = m.get(&(rec as u32)).and_then(|n| n.strip_prefix("agg:").map(String::from));
                        if tname.is_none() {
                            if let Some(t) = p.funcs.get(fi).and_then(|_| f.param_types.iter().enumerate().find(|(k, _)| f.blocks.first().map(|b0| b0.params.get(*k) == Some(&rec)).unwrap_or(false)).map(|(_, t)| t.clone())) {
                                if !t.is_empty() { tname = Some(t); }
                            }
                        }
                        if tname.is_none() {
                            let cands: alloc::vec::Vec<&easy_lang_ir::TypeDef> = p.types.iter().filter(|t| t.fields.iter().any(|(fnm, _)| fnm == field)).collect();
                            if cands.len() == 1 { tname = Some(cands[0].name.clone()); }
                        }
                        let Some(tn) = tname else { continue };
                        let Some(td) = p.types.iter().find(|t| t.name == tn) else { continue };
                        let Some((_, fty)) = td.fields.iter().find(|(n, _)| n == field) else { continue };
                        let llty = match fty {
                            easy_lang_ir::TyRef::Scalar(easy_lang_ir::Ty::F64) | easy_lang_ir::TyRef::Scalar(easy_lang_ir::Ty::F32) => "double",
                            easy_lang_ir::TyRef::Scalar(easy_lang_ir::Ty::I32) => "i32",
                            easy_lang_ir::TyRef::Scalar(easy_lang_ir::Ty::I16) => "i16",
                            easy_lang_ir::TyRef::Scalar(easy_lang_ir::Ty::I8) => "i8",
                            easy_lang_ir::TyRef::Named(_) => "ptr",
                            _ => "i64",
                        };
                        // Annotate the record register as `agg:T` so backends can resolve its
                        // Gep field accesses from the `types` layout without hand-written notes.
                        let _ = (load, val, llty);
                        m.entry(rec as u32).or_insert_with(|| alloc::format!("agg:{}", tn));
                        let _ = td;
                    }
                }
                let _ = type_names;
                if !m.is_empty() { rn.insert(fi as u16, m); }
            }
            rn
        },
        mem_info,
        // Propagate literal source defaults (HIR `Func::defaults`) so backends can expand
        // omitted trailing arguments at call sites.
        default_args: {
            let mut m: alloc::collections::BTreeMap<u16, alloc::collections::BTreeMap<u32, i64>> = alloc::collections::BTreeMap::new();
            for (fi, f) in p.funcs.iter().enumerate() {
                let mut d = alloc::collections::BTreeMap::new();
                for (k, v) in f.defaults.iter().enumerate() {
                    if let Some(x) = v { d.insert(k as u32, *x); }
                }
                if !d.is_empty() { m.insert(fi as u16, d); }
            }
            m
        },
        type_fields: {
            let mut tf: alloc::collections::BTreeMap<String, alloc::collections::BTreeMap<String, String>> = alloc::collections::BTreeMap::new();
            for t in &p.types {
                let mut fm = alloc::collections::BTreeMap::new();
                for (n, fty) in &t.fields {
                    let llty = match fty {
                        easy_lang_ir::TyRef::Scalar(easy_lang_ir::Ty::F64) | easy_lang_ir::TyRef::Scalar(easy_lang_ir::Ty::F32) => "double",
                        easy_lang_ir::TyRef::Scalar(easy_lang_ir::Ty::I32) => "i32",
                        easy_lang_ir::TyRef::Scalar(easy_lang_ir::Ty::I16) => "i16",
                        easy_lang_ir::TyRef::Scalar(easy_lang_ir::Ty::I8) => "i8",
                        easy_lang_ir::TyRef::Named(_) => "ptr",
                        _ => "i64",
                    };
                    fm.insert(n.clone(), String::from(llty));
                }
                if !fm.is_empty() { tf.insert(t.name.clone(), fm); }
            }
            tf
        },
    };
    let _ = &mut prog;
    if link {
        // Resolve portable foreign symbols (`std/…`) to their runtime ops, then link the MIR-written
        // runtime library (lists/dicts) into the program when used.
        crate::rtlib::resolve_foreign_default(&mut prog, &[]);
        crate::rtlib::link_rtlib(&mut prog);
    }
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
        // A function with no `Ret` that ends in `Halt` returns the zero word (I64); a function
        // that merely falls off has no declared value (Unit).
        .unwrap_or_else(|| {
            if f.blocks.iter().any(|b| matches!(b.term, hir::Term::Halt)) { MTy::I64 } else { MTy::Unit }
        });
    (param_tys, ret_ty)
}

/// Parse a descriptor suffix of a foreign symbol: `name(DI)D` -> ([[F64, I64]], Some(F64)).
/// Symbols without a `(...)` suffix use the legacy all-I64 word ABI.
fn foreign_desc_types(name: &str) -> (Vec<MTy>, Option<MTy>) {
    let Some(lp) = name.rfind('(') else { return (Vec::new(), None); };
    let desc = &name[lp..];
    let (params, ret) = desc.split_once(')').unwrap_or((desc, ""));
    let mut out = Vec::new();
    let cs: Vec<char> = params.chars().skip(1).collect();
    let mut i = 0usize;
    while i < cs.len() {
        match cs[i] {
            '[' => {
                // array: consume dimensions and the element type, travels as a single word/ref
                while i < cs.len() && cs[i] == '[' { i += 1; }
                if i < cs.len() && cs[i] == 'L' { while i < cs.len() && cs[i] != ';' { i += 1; } }
                i += 1;
                out.push(MTy::I64);
            }
            'L' => { while i < cs.len() && cs[i] != ';' { i += 1; } i += 1; out.push(MTy::I64); }
            'D' | 'F' => { i += 1; out.push(MTy::F64); }
            _ => { i += 1; out.push(MTy::I64); }
        }
    }
    let r = match ret.chars().next() {
        Some('D') | Some('F') => Some(MTy::F64),
        Some('V') => None,
        Some(_) => Some(MTy::I64),
        None => None,
    };
    (out, r)
}

fn b0_param(f: &hir::Func, k: usize) -> Option<u32> { f.blocks.first().and_then(|b| b.params.get(k)).map(|r| *r as u32) }

fn lower_func(
    f: &hir::Func,
    p_ref: &hir::Program,
    globals: &mut Vec<Global>,
    fields: &[String],
    sigs: &[(Vec<MTy>, MTy)],
    fnames: &alloc::collections::BTreeMap<String, u16>,
    gen_twins: &alloc::collections::BTreeMap<u16, u16>,
    list_set: &alloc::collections::BTreeSet<hir::Reg>,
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
    // Record/struct provenance (a record value or a reference cell wrapping one), for printing.
    let ret_rec = hir::provenance::functions_returning_rec(&p_ref.funcs);
    let rec_of = hir::provenance::build_rec_slot(f, &ret_rec);
    // String provenance: registers holding string handles (including list-of-strings elements
    // loaded through polymorphic collection gets) so comparisons/printing dispatch at runtime.
    let (ret_str, sp_map, ret_str_list, slp_map, slf) = hir::provenance::functions_str_ret_and_params(&p_ref.funcs);
    let fi = p_ref.funcs.iter().position(|g| core::ptr::eq(g, f)).unwrap_or(0) as u16;
    let my_sp = sp_map.get(&fi).cloned().unwrap_or_default();
    let my_slp = slp_map.get(&fi).cloned().unwrap_or_default();
    let mut sl_set: alloc::collections::BTreeSet<u32> = alloc::collections::BTreeSet::new();
    let mut str_set: alloc::collections::BTreeSet<u32> = alloc::collections::BTreeSet::new();
    for _ in 0..8 {
        let ss = hir::provenance::str_regs_p(f, &ret_str, &sl_set, &alloc::collections::BTreeMap::new(), &my_sp, true);
        let sl = hir::provenance::str_list_regs_pp(f, &ss, &ret_str_list, &my_slp, &slf);
        if ss == str_set && sl == sl_set { break; }
        str_set = ss; sl_set = sl;
    }
    let mut blocks: Vec<MBlock> = Vec::with_capacity(f.blocks.len());
    for b in &f.blocks {
        let params: Vec<VReg> = b.params.iter().map(|&r| r as VReg).collect();
        let mut out: Vec<MInst> = Vec::new();
        for ins in &b.insts {
            lower_inst(&mut func, globals, fields, &mut out, ins, f, sigs, &closures, fnames, gen_twins, list_set, &rec_of, &str_set)?;
        }
        // Lower the terminator, emitting any coercion instructions its operands need (block
        // parameters have fixed MIR types; HIR edges may pass a different integer width).
        let term = match &b.term {
            hir::Term::Halt => {
                // Halt returns from the function with a zero of its declared return type.
                let ty = if func.ret_ty == MTy::Unit { MTy::I64 } else { func.ret_ty };
                let z = func.new_reg(ty);
                out.push(MInst::Const { dst: z, ty, val: 0 });
                MTerm::Ret { val: z }
            }
            hir::Term::Jmp(target, args) => {
                let mut av = Vec::with_capacity(args.len());
                for (k, &a) in args.iter().enumerate() {
                    let want = f.blocks.get(*target as usize)
                        .and_then(|b| b.params.get(k))
                        .and_then(|&p| func.ty_of(p as VReg)).unwrap_or(MTy::I64);
                    av.push(coerce(&mut func, &mut out, a as VReg, want));
                }
                MTerm::Jmp { target: *target as BlockId, args: av }
            }
            hir::Term::Br(c, t, ta, e, ea) => {
                let cond0 = *c as VReg;
                let cond = if func.ty_of(cond0) == Some(MTy::I8) {
                    cond0
                } else {
                    // any integer condition: compare against zero
                    let cty = func.ty_of(cond0).unwrap_or(MTy::I64);
                    let z = func.new_reg(cty);
                    out.push(MInst::Const { dst: z, ty: cty, val: 0 });
                    let b8 = func.new_reg(MTy::I8);
                    out.push(MInst::Cmp { dst: b8, pred: MCmp::Ne, ty: cty, a: cond0, b: z });
                    b8
                };
                let mut targs = Vec::with_capacity(ta.len());
                for (k, &a) in ta.iter().enumerate() {
                    let want = f.blocks.get(*t as usize)
                        .and_then(|b| b.params.get(k))
                        .and_then(|&p| func.ty_of(p as VReg)).unwrap_or(MTy::I64);
                    targs.push(coerce(&mut func, &mut out, a as VReg, want));
                }
                let mut fargs = Vec::with_capacity(ea.len());
                for (k, &a) in ea.iter().enumerate() {
                    let want = f.blocks.get(*e as usize)
                        .and_then(|b| b.params.get(k))
                        .and_then(|&p| func.ty_of(p as VReg)).unwrap_or(MTy::I64);
                    fargs.push(coerce(&mut func, &mut out, a as VReg, want));
                }
                MTerm::Br { cond, t: *t as BlockId, targs, f: *e as BlockId, fargs }
            }
            hir::Term::Ret(r) => {
                let rt = func.ret_ty;
                let v = coerce(&mut func, &mut out, *r as VReg, rt);
                MTerm::Ret { val: v }
            }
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

/// Resolve a HIR register index to a MIR register holding an F64 value.
fn af64(func: &mut MFunc, out: &mut Vec<MInst>, r: hir::Reg) -> VReg {
    let src = r as VReg;
    let ts = func.ty_of(src).unwrap_or(MTy::F64);
    if ts == MTy::F64 {
        src
    } else {
        let d = func.new_reg(MTy::F64);
        out.push(MInst::Cast { dst: d, from: ts, to: MTy::F64, src });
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

#[allow(dead_code)]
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

/// Registers holding list values (for `a + b` list concatenation vs string/int add): a local
/// fixpoint over NewList/Concat/Append results, block params and copies.
fn list_set_for(p: &hir::Program, f: &hir::Func) -> alloc::collections::BTreeSet<hir::Reg> {
    use hir::Inst as I;
    let mut is_list: alloc::collections::BTreeSet<hir::Reg> = alloc::collections::BTreeSet::new();
    for _ in 0..8 {
        let mut changed = false;
        for b in &f.blocks {
            for ins in &b.insts {
                match ins {
                    I::CollOp(r, hir::CollOp::NewList | hir::CollOp::Concat | hir::CollOp::Slice, _) => {
                        if is_list.insert(*r) { changed = true; }
                    }
                    I::Builtin(r, hir::B::Append | hir::B::Split | hir::B::Sorted | hir::B::Reversed
                        | hir::B::Keys | hir::B::Values | hir::B::Zip | hir::B::Range | hir::B::Range1
                        | hir::B::Enumerate | hir::B::SetNew | hir::B::SetAdd | hir::B::SetUnion
                        | hir::B::SetIntersection | hir::B::SetDifference, _) => {
                        if is_list.insert(*r) { changed = true; }
                    }
                    I::Builtin(r, hir::B::Append, args) => { if let Some(&x) = args.first() { if is_list.insert(x) { changed = true; } } if is_list.insert(*r) {} }
                    I::Bin(r, hir::BinOp::Add, a, b2) => {
                        if is_list.contains(a) && is_list.contains(b2) { if is_list.insert(*r) { changed = true; } }
                    }
                    I::Copy(r, a) => { if is_list.contains(a) || matches!(f.types.get(*a as usize), Some(hir::Ty::Unit)) && false { if is_list.insert(*r) { changed = true; } } }
                    I::Call(r, fi, _) => {
                        // callee returns a list if its body returns a list reg
                        if let Some(g) = p.funcs.get(*fi as usize) {
                            if g.blocks.iter().any(|bb| matches!(bb.term, hir::Term::Ret(rr) if is_list.contains(&rr))) {
                                if is_list.insert(*r) { changed = true; }
                            }
                        }
                    }
                    _ => {}
                }
            }
            match &b.term {
                hir::Term::Jmp(t, args) => {
                    if let Some(tb) = f.blocks.get(*t as usize) {
                        for (pp, a) in tb.params.iter().zip(args) { if is_list.contains(a) { if is_list.insert(*pp) { changed = true; } } }
                    }
                }
                hir::Term::Br(_, t, ta, e, ea) => {
                    if let Some(tb) = f.blocks.get(*t as usize) { for (pp, a) in tb.params.iter().zip(ta) { if is_list.contains(a) { if is_list.insert(*pp) { changed = true; } } } }
                    if let Some(eb) = f.blocks.get(*e as usize) { for (pp, a) in eb.params.iter().zip(ea) { if is_list.contains(a) { if is_list.insert(*pp) { changed = true; } } } }
                }
                _ => {}
            }
        }
        if !changed { break; }
    }
    is_list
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
    list_set: &alloc::collections::BTreeSet<hir::Reg>,
    rec_of: &alloc::collections::BTreeMap<u32, (Vec<String>, bool)>,
    str_set: &alloc::collections::BTreeSet<u32>,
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
                    match t {
                        Some(hir::Ty::Str) => v,
                        // A dynamically-typed (Unit) operand may hold either a string handle (a
                        // list-of-strings element) or an integer: ValToStr dispatches at runtime.
                        Some(hir::Ty::Unit) | None => {
                            let s = func.new_reg(MTy::I64);
                            out.push(MInst::Call { dst: Some(s), callee: Callee::Runtime(Rt::ValToStr), args: alloc::vec![v] });
                            s
                        }
                        // A statically numeric operand is an integer to format.
                        _ => {
                            let s = func.new_reg(MTy::I64);
                            out.push(MInst::Call { dst: Some(s), callee: Callee::Runtime(Rt::IntToStr), args: alloc::vec![v] });
                            s
                        }
                    }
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
                    hir::BinOp::Mul => {
                        // string repetition: "ab" * 3 — the count is the raw integer operand.
                        let (sv, nv) = if ta == Some(hir::Ty::Str) { (av, as_i64(func, out, *b)) } else { (bv, as_i64(func, out, *a)) };
                        let tmp = func.new_reg(MTy::I64);
                        out.push(MInst::Call { dst: Some(tmp), callee: Callee::Runtime(Rt::StrRepeat), args: alloc::vec![sv, nv] });
                        store_into(func, out, *r, tmp, MTy::I64);
                        return Ok(());
                    }
                    hir::BinOp::Lt | hir::BinOp::Le | hir::BinOp::Gt | hir::BinOp::Ge => {
                        let tmp = func.new_reg(MTy::I64);
                        out.push(MInst::Call { dst: Some(tmp), callee: Callee::Runtime(Rt::StrCmp), args: alloc::vec![av, bv] });
                        let zero = const_i64(func, out, 0);
                        let pred = match op {
                            hir::BinOp::Lt => MCmp::LtS,
                            hir::BinOp::Le => MCmp::LeS,
                            hir::BinOp::Gt => MCmp::GtS,
                            _ => MCmp::GeS,
                        };
                        let c = func.new_reg(MTy::I8);
                        out.push(MInst::Cmp { dst: c, pred, ty: MTy::I64, a: tmp, b: zero });
                        let dst = *r as VReg;
                        let td = func.ty_of(dst).unwrap_or(MTy::I8);
                        if td == MTy::I8 {
                            out.push(MInst::Copy { dst, src: c });
                        } else {
                            out.push(MInst::Cast { dst, from: MTy::I8, to: td, src: c });
                        }
                        return Ok(());
                    }
                    _ => {
                        return Err(format!("mir: unsupported string BinOp {:?}", op));
                    }
                }
            }
            let _ = f;
            // List concatenation: `a + b` where both operands are list-valued (a fresh mutable list).
            if matches!(op, hir::BinOp::Add) && list_set.contains(a) && list_set.contains(b) {
                let la = as_i64(func, out, *a);
                let lb = as_i64(func, out, *b);
                let tmp = func.new_reg(MTy::I64);
                out.push(MInst::Call { dst: Some(tmp), callee: Callee::Runtime(Rt::ListConcat), args: alloc::vec![la, lb] });
                store_into(func, out, *r, tmp, MTy::I64);
                return Ok(());
            }
            // Dynamic comparisons: operands statically typed `Unit` are runtime values that may be
            // strings (list elements) or integers. Use the runtime key comparator (lexicographic
            // for string pointers, signed integer otherwise) so sorting/indexing string lists works.
            // Runtime-dynamic comparison: an I64/Unit operand may actually hold a string handle
            // (e.g. a list-of-strings element loaded through a polymorphic collection get), so
            // ordering uses the runtime key comparator (lexicographic for string pointers,
            // signed integer otherwise) and equality the runtime key-equality helper. Tracked at
            // runtime with a pointer-range test, so plain integer compares stay correct.
            // Only Unit-typed operands are *truly* dynamic (they may be a list-of-strings element
            // holding a string handle); a comparison between plain I64 values stays an integer
            // compare, keeping every target's fast path (and avoiding a runtime call per loop
            // condition).
            let a_dyn = matches!(f.types.get(*a as usize), Some(hir::Ty::Unit)) || str_set.contains(&(*a as u32));
            let b_dyn = matches!(f.types.get(*b as usize), Some(hir::Ty::Unit)) || str_set.contains(&(*b as u32));
            if op.is_compare() && (a_dyn || b_dyn) {
                let av = as_i64(func, out, *a);
                let bv = as_i64(func, out, *b);
                let tmp = func.new_reg(MTy::I64);
                if matches!(op, hir::BinOp::Eq | hir::BinOp::Ne) {
                    out.push(MInst::Call { dst: Some(tmp), callee: Callee::Runtime(Rt::KeyEq), args: alloc::vec![av, bv] });
                    let zero = const_i64(func, out, 0);
                    let c = func.new_reg(MTy::I8);
                    let pred = if matches!(op, hir::BinOp::Eq) { MCmp::Ne } else { MCmp::Eq };
                    out.push(MInst::Cmp { dst: c, pred, ty: MTy::I64, a: tmp, b: zero });
                    let dst = *r as VReg;
                    let td = func.ty_of(dst).unwrap_or(MTy::I8);
                    if td == MTy::I8 { out.push(MInst::Copy { dst, src: c }); }
                    else { out.push(MInst::Cast { dst, from: MTy::I8, to: td, src: c }); }
                    return Ok(());
                }
                out.push(MInst::Call { dst: Some(tmp), callee: Callee::Runtime(Rt::KeyCmp), args: alloc::vec![av, bv] });
                let zero = const_i64(func, out, 0);
                let pred = match op {
                    hir::BinOp::Lt => MCmp::LtS,
                    hir::BinOp::Le => MCmp::LeS,
                    hir::BinOp::Gt => MCmp::GtS,
                    hir::BinOp::Ge => MCmp::GeS,
                    _ => MCmp::LtS,
                };
                let c = func.new_reg(MTy::I8);
                out.push(MInst::Cmp { dst: c, pred, ty: MTy::I64, a: tmp, b: zero });
                let dst = *r as VReg;
                let td = func.ty_of(dst).unwrap_or(MTy::I8);
                if td == MTy::I8 { out.push(MInst::Copy { dst, src: c }); }
                else { out.push(MInst::Cast { dst, from: MTy::I8, to: td, src: c }); }
                return Ok(());
            }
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
            // A name that is a program function links directly; any other name is an open
            // **foreign symbol** call (`std/…`, `opt/<target>/…`, `ext/<target>/…`) resolved later
            // by the runtime library / backend. The IR carries only the name string.
            if let Some(&fi) = fnames.get(name) {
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
            } else {
                // Word ABI with descriptor-driven argument/return types: the symbol carries either a
                // bare name (legacy word ABI: all params/results I64) or `...(<desc>)<ret>`, where
                // `D` params/results travel as F64 and `J`/`I`/`Z`/`C`/refs as I64 words.
                let (mut arg_tys, ret_ty_opt) = foreign_desc_types(name);
                // Hosted object/interface method calls carry the receiver as an extra leading
                // argument that is not part of the JVM descriptor.
                if name.contains("/obj-method/") || name.contains("/iface-method/") {
                    arg_tys.insert(0, MTy::I64);
                }
                let av: Vec<VReg> = args.iter().enumerate().map(|(k, &a)| {
                    let want = arg_tys.get(k).copied().unwrap_or(MTy::I64);
                    coerce(func, out, a as VReg, want)
                }).collect();
                let td = func.ty_of(*r as VReg).unwrap_or(MTy::I64);
                let rty = ret_ty_opt.unwrap_or(MTy::I64);
                if td == MTy::Unit {
                    out.push(MInst::Call { dst: None, callee: Callee::Foreign(name.clone()), args: av });
                } else if td == rty {
                    out.push(MInst::Call { dst: Some(*r as VReg), callee: Callee::Foreign(name.clone()), args: av });
                } else {
                    let tmp = func.new_reg(rty);
                    out.push(MInst::Call { dst: Some(tmp), callee: Callee::Foreign(name.clone()), args: av });
                    out.push(MInst::Cast { dst: *r as VReg, from: rty, to: td, src: tmp });
                }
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
                    // Print booleans as the words `true`/`false`, matching the reference
                    // interpreter and every host language (Java/C#/JS/Erlang/Python).
                    let v = coerce(func, out, *reg as VReg, MTy::I64);
                    out.push(MInst::Call { dst: None, callee: Callee::Runtime(Rt::PrintBool), args: alloc::vec![v] });
                }
                // Scalar I64 values print as integers unless a provenance analysis says they hold
                // a string/list/dict/record (e.g. a list-of-strings element or a str record field);
                // those go through PrintVal. Unit-typed values are always dynamic (PrintVal).
                hir::Ty::I64 => {
                    // An I64-typed register may hold a plain integer or a dynamically-typed handle
                    // (a string element of a list, a dict value, a list/dict/record handle); use
                    // the dynamic printer, which dispatches on the value's runtime shape.
                    let v = coerce(func, out, *reg as VReg, MTy::I64);
                    out.push(MInst::Call { dst: None, callee: Callee::Runtime(Rt::PrintVal), args: alloc::vec![v] });
                }
                _ => {
                    let v = coerce(func, out, *reg as VReg, MTy::I64);
                    out.push(MInst::Call { dst: None, callee: Callee::Runtime(Rt::PrintVal), args: alloc::vec![v] });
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
        I::CollOp(r, op, args) => lower_collop(func, out, *r as VReg, *op, args, f, str_set, list_set)?,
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
            // Self-describing record block: [magic @0][meta_ptr @8][field0 @16][field1 @24]...
            // fields are placed at their global field-table index (16 + fi*8). The metadata blob
            // encodes the sorted display order: repeated `name\0` + 8-byte field index, then `\0`.
            let mut entries: Vec<(String, u32)> = Vec::new();
            for (slot, (name, _)) in fs.iter().enumerate() {
                let gi = fields.iter().position(|fname| fname == name).unwrap_or(slot) as u32;
                entries.push((name.clone(), gi));
            }
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            let mut meta: Vec<u8> = Vec::new();
            for (n, idx) in &entries {
                meta.extend_from_slice(n.as_bytes());
                meta.push(0);
                meta.extend_from_slice(&(*idx as u64).to_le_bytes());
            }
            meta.push(0);
            let gid = globals.len() as GlobalId;
            globals.push(Global { name: format!("__recmeta_{}", gid), bytes: meta, is_str: false });
            let n = (fields.len() + 2).max(1) as i64;
            let size = const_i64(func, out, n * 8);
            let raw = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(raw), callee: Callee::Runtime(Rt::Alloc), args: alloc::vec![size] });
            let ptr = handle_to_ptr(func, out, raw);
            let magic = const_i64(func, out, 0x5245_4331);
            out.push(MInst::Store { ty: MTy::I64, addr: ptr, val: magic });
            let mptr = func.new_reg(MTy::Ptr);
            out.push(MInst::AddrOf { dst: mptr, global: gid });
            let mph = func.new_reg(MTy::I64);
            out.push(MInst::Cast { dst: mph, from: MTy::Ptr, to: MTy::I64, src: mptr });
            let off1 = const_i64(func, out, 1);
            let maddr = func.new_reg(MTy::Ptr);
            out.push(MInst::Gep { dst: maddr, base: ptr, idx: off1, scale: 8 });
            out.push(MInst::Store { ty: MTy::I64, addr: maddr, val: mph });
            for (name, v) in fs.iter() {
                let fi = field_idx(fields, name)?;
                let off = const_i64(func, out, (fi + 2) as i64);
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
            let off = const_i64(func, out, (idx + 2) as i64);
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
            let off = const_i64(func, out, (idx + 2) as i64);
            let addr = func.new_reg(MTy::Ptr);
            out.push(MInst::Gep { dst: addr, base, idx: off, scale: 8 });
            let vv = as_i64(func, out, *val);
            out.push(MInst::Store { ty: MTy::I64, addr, val: vv });
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Cast { dst, from: MTy::Ptr, to: MTy::I64, src: base });
        }
        I::NewObj(r, fs) => {
            // Object layout: [refcount @0][reserved @8][field_i @(16 + i*8)...]. A fresh object
            // starts with a strong refcount of 1 (released by ObjRelease -> deinit marker).
            let n = (fields.len().max(fs.len()) + 2).max(1) as i64;
            let size = const_i64(func, out, n * 8);
            let raw = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(raw), callee: Callee::Runtime(Rt::Alloc), args: alloc::vec![size] });
            let ptr = handle_to_ptr(func, out, raw);
            let one = const_i64(func, out, 1);
            out.push(MInst::Store { ty: MTy::I64, addr: ptr, val: one });
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Copy { dst, src: raw });
        }
        I::ObjGet(r, obj, name) => {
            let idx = field_idx(fields, name)?;
            let base = { let h = as_i64(func, out, *obj); handle_to_ptr(func, out, h) };
            let off = const_i64(func, out, (idx + 2) as i64);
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
            let off = const_i64(func, out, (idx + 2) as i64);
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
        I::ExcPending(r) | I::ExcTakeValue(r) | I::ExcTakeTag(r) => {
            let rt = match ins {
                I::ExcPending(_) => Rt::ExcPending,
                I::ExcTakeValue(_) => Rt::ExcTakeValue,
                _ => Rt::ExcTakeTag,
            };
            let d = *r as VReg;
            let dty = func.ty_of(d).unwrap_or(MTy::I64);
            if dty == MTy::I64 {
                out.push(MInst::Call { dst: Some(d), callee: Callee::Runtime(rt), args: Vec::new() });
            } else {
                // A narrower HIR slot (e.g. `ExcPending` yields `Ty::Bool` -> MTy::I8): the
                // runtime produces an I64 word; cast it into the slot so every use of the HIR
                // register sees a defined value.
                let tmp = func.new_reg(MTy::I64);
                out.push(MInst::Call { dst: Some(tmp), callee: Callee::Runtime(rt), args: Vec::new() });
                out.push(MInst::Cast { dst: d, from: MTy::I64, to: dty, src: tmp });
            }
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

        // ---- first-class closures / thunks ----
        // A closure VALUE is a heap block `[code @0][ncaps @8][cap0 @16]...` where `code` is the
        // target function's address (or a VM-specific callable index, cast to I64). Captured
        // values and explicit arguments are all passed as I64 words on invocation. This uniform
        // representation lets closures cross function boundaries (user higher-order functions).
        I::MakeClosure(r, fi, caps) | I::MakeThunk(r, fi, caps) => {
            let n = caps.len() as i64;
            let size = const_i64(func, out, 16 + 8 * n);
            let h = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(h), callee: Callee::Runtime(Rt::Alloc), args: alloc::vec![size] });
            let hp = handle_to_ptr(func, out, h);
            let fp = func.new_reg(MTy::Ptr);
            out.push(MInst::FuncAddr { dst: fp, func: *fi as FuncId });
            let code = func.new_reg(MTy::I64);
            out.push(MInst::Cast { dst: code, from: MTy::Ptr, to: MTy::I64, src: fp });
            out.push(MInst::Store { ty: MTy::I64, addr: hp, val: code });
            let nv = const_i64(func, out, n);
            let off1 = const_i64(func, out, 1);
            let a8 = func.new_reg(MTy::Ptr);
            out.push(MInst::Gep { dst: a8, base: hp, idx: off1, scale: 8 });
            out.push(MInst::Store { ty: MTy::I64, addr: a8, val: nv });
            for (k, &c) in caps.iter().enumerate() {
                let cv = as_i64(func, out, c);
                let off = const_i64(func, out, 2 + k as i64);
                let addr = func.new_reg(MTy::Ptr);
                out.push(MInst::Gep { dst: addr, base: hp, idx: off, scale: 8 });
                out.push(MInst::Store { ty: MTy::I64, addr, val: cv });
            }
            store_into(func, out, *r, h, MTy::I64);
        }
        I::CallInd(r, freg, arg) => {
            emit_closure_call(func, out, Some(*r as VReg), *freg, &[*arg]);
        }
        I::CallInd2(r, freg, a1, a2) => {
            emit_closure_call(func, out, Some(*r as VReg), *freg, &[*a1, *a2]);
        }
        I::Apply(r, freg, args) => {
            emit_closure_call(func, out, Some(*r as VReg), *freg, args);
        }
        I::Force(r, thunk) => {
            emit_closure_call(func, out, Some(*r as VReg), *thunk, &[]);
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
        // ---- lightweight processes (Erlang-style spawn/!/receive) ----
        I::ProcSpawn(r, clo) => {
            let cv = coerce(func, out, *clo as VReg, MTy::I64);
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Call { dst: Some(dst), callee: Callee::Runtime(Rt::ProcSpawn), args: alloc::vec![cv] });
        }
        I::ProcSelf(r) => {
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Call { dst: Some(dst), callee: Callee::Runtime(Rt::ProcSelf), args: Vec::new() });
        }
        I::ProcSend(pid, val) => {
            let pv = coerce(func, out, *pid as VReg, MTy::I64);
            let vv = coerce(func, out, *val as VReg, MTy::I64);
            out.push(MInst::Call { dst: None, callee: Callee::Runtime(Rt::ProcSend), args: alloc::vec![pv, vv] });
        }
        I::ProcRecvIf(r, pred) => {
            let pv = coerce(func, out, *pred as VReg, MTy::I64);
            let dst = dst_reg(func, *r, MTy::I64);
            out.push(MInst::Call { dst: Some(dst), callee: Callee::Runtime(Rt::ProcRecvIf), args: alloc::vec![pv] });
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
        I::Yield(_val) => {
            // The body of a generator is lowered through its twin (`__gen_<i>`), which rewrites
            // every Yield into a ListPush onto the hidden collector parameter; `GenNew` calls the
            // twin. The original function itself is never used as a stepwise generator, so a
            // Yield there is a no-op (matching the interpreter, which does nothing on Yield in the
            // original body).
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
    str_set: &alloc::collections::BTreeSet<u32>,
    list_set: &alloc::collections::BTreeSet<hir::Reg>,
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
            // Polymorphic at runtime: frontends emit ListGet for list indexing and sometimes for
            // dict indexing (when the static kind isn't known); DictGet dispatches dict vs list.
            // A statically-Str receiver indexes characters (1-char string result).
            let is_str = matches!(f.types.get(args[0] as usize), Some(hir::Ty::Str));
            let l = a64(func, out, args[0]);
            let i = a64(func, out, args[1]);
            let d = a64(func, out, r);
            if is_str {
                out.push(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::StrIndex), args: alloc::vec![l, i] });
            } else {
                out.push(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::DictGet), args: alloc::vec![l, i] });
            }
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
            // Frontends use DictGet for both list and string indexing as well as dict lookup, so the
            // runtime dispatches at runtime by value kind. String values are raw C-string pointers;
            // the operand's HIR static type tells us when it is a string (1-char string result).
            let is_str = matches!(f.types.get(args[0] as usize), Some(hir::Ty::Str));
            let dd = a64(func, out, args[0]);
            let k = a64(func, out, args[1]);
            let d = a64(func, out, r);
            if is_str {
                out.push(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::StrCharAt), args: alloc::vec![dd, k] });
            } else {
                out.push(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::DictGet), args: alloc::vec![dd, k] });
            }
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
            // `Len` is polymorphic over strings, lists and dicts. A statically-Str operand uses the
            // string byte length; a dynamically-typed (Unit) operand uses LenDyn (runtime shape
            // dispatch: string pointer / collection block); list/dict registers use ListLen (the
            // rtlib helper checks the collection tag at runtime).
            let ty = f.types.get(args[0] as usize).copied();
            let c = a64(func, out, args[0]);
            let d = a64(func, out, r);
            let rt = if str_set.contains(&(args[0] as u32)) {
                Rt::StrLenBytes
            } else {
                match ty {
                    Some(hir::Ty::Str) => Rt::StrLenBytes,
                    // `Unit` and untyped `I64` (dynamic-language parameters) may hold a string
                    // handle or a list/dict handle: dispatch at runtime by value shape.
                    Some(hir::Ty::Unit) | Some(hir::Ty::I64) | None => Rt::LenDyn,
                    _ => Rt::ListLen,
                }
            };
            out.push(MInst::Call { dst: Some(d), callee: Callee::Runtime(rt), args: alloc::vec![c] });
        }
        C::Slice => {
            let s = a64(func, out, args[0]);
            let a = a64(func, out, args[1]);
            let b = a64(func, out, args[2]);
            let d = a64(func, out, r);
            let is_list = list_set.contains(&args[0]) || matches!(f.types.get(args[0] as usize), Some(hir::Ty::Unit));
            let rt = if is_list && !str_set.contains(&(args[0] as u32)) { Rt::ListSlice } else { Rt::StrSlice };
            out.push(MInst::Call { dst: Some(d), callee: Callee::Runtime(rt), args: alloc::vec![s, a, b] });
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
        B::TypeOf => {
            // Runtime type tag as a string handle: "str" when the value is a tagged string
            // (StrConcat with the empty string has the same string-ness test), else "".
            // Backends lower this via the portable StrEq-based helpers below.
            let v = a64(func, out, args[0]);
            let __t = func.new_reg(MTy::I64);
            // Use the runtime's string tag test: StrConcat of the value with a type probe string.
            // Simplest portable form: runtime Rt::TypeOf handles the tag test per backend.
            out.push(MInst::Call { dst: Some(__t), callee: Callee::Runtime(Rt::TypeOf), args: alloc::vec![v] });
            store_into(func, out, r, __t, MTy::I64);
        }
        B::Str => {
            let arg_ty = f.types.get(args[0] as usize).copied();
            let v = a64(func, out, args[0]);
            let __t = func.new_reg(MTy::I64);
            match arg_ty {
                Some(hir::Ty::Str) => out.push(MInst::Copy { dst: __t, src: v }),
                Some(hir::Ty::Unit) | None => out.push(MInst::Call { dst: Some(__t), callee: Callee::Runtime(Rt::ValToStr), args: alloc::vec![v] }),
                Some(hir::Ty::F64) | Some(hir::Ty::F32) => out.push(MInst::Call { dst: Some(__t), callee: Callee::Runtime(Rt::ValToStr), args: alloc::vec![v] }),
                _ => out.push(MInst::Call { dst: Some(__t), callee: Callee::Runtime(Rt::IntToStr), args: alloc::vec![v] }),
            }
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
            // Portable semantic `std/list/sum` via an open foreign symbol: the default runtime
            // library implements it with a loop; a backend may override it with a native facility
            // (e.g. CLR System.Linq.Enumerable.Sum) without the IR knowing.
            let l = a64(func, out, args[0]);
            let __t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(__t), callee: Callee::Foreign(String::from(crate::rtlib::SYM_LIST_SUM)), args: alloc::vec![l] });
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
            // Polymorphic: a Str receiver does a substring test (Rt::StrContains), otherwise a
            // list membership scan (Rt::ListContains).
            let is_str = matches!(f.types.get(args[0] as usize), Some(hir::Ty::Str));
            let l = a64(func, out, args[0]);
            let v = a64(func, out, args[1]);
            let __t = func.new_reg(MTy::I64);
            let rt = if is_str { Rt::StrContains } else { Rt::ListContains };
            out.push(MInst::Call { dst: Some(__t), callee: Callee::Runtime(rt), args: alloc::vec![l, v] });
            store_into(func, out, r, __t, MTy::I64);
        }
        B::IndexOf => {
            let is_str = matches!(f.types.get(args[0] as usize), Some(hir::Ty::Str));
            let l = a64(func, out, args[0]);
            let v = a64(func, out, args[1]);
            let __t = func.new_reg(MTy::I64);
            let rt = if is_str { Rt::StrFind } else { Rt::ListIndexOf };
            out.push(MInst::Call { dst: Some(__t), callee: Callee::Runtime(rt), args: alloc::vec![l, v] });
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
        // ---- strings ----
        B::Upper => {
            let v = a64(func, out, args[0]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::StrUpper), args: alloc::vec![v] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::Lower => {
            let v = a64(func, out, args[0]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::StrLower), args: alloc::vec![v] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::Strip => {
            let v = a64(func, out, args[0]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::StrTrim), args: alloc::vec![v] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::Find => {
            let v = a64(func, out, args[0]);
            let n = a64(func, out, args[1]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::StrFind), args: alloc::vec![v, n] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::LastIndex => {
            // Polymorphic: string receiver -> last substring offset; list receiver -> last index
            // of an equal element (-1 if absent).
            let is_str = matches!(f.types.get(args[0] as usize), Some(hir::Ty::Str));
            let v = a64(func, out, args[0]);
            let n = a64(func, out, args[1]);
            let t = func.new_reg(MTy::I64);
            if is_str {
                out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::StrLastIndex), args: alloc::vec![v, n] });
            } else {
                out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::ListLastIndex), args: alloc::vec![v, n] });
            }
            store_into(func, out, r, t, MTy::I64);
        }
        B::StartsWith => {
            let v = a64(func, out, args[0]);
            let n = a64(func, out, args[1]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::StrStartsWith), args: alloc::vec![v, n] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::EndsWith => {
            let v = a64(func, out, args[0]);
            let n = a64(func, out, args[1]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::StrEndsWith), args: alloc::vec![v, n] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::Replace | B::Replace3 => {
            let v = a64(func, out, args[0]);
            let from = a64(func, out, args[1]);
            let to = a64(func, out, args[2]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::StrReplace), args: alloc::vec![v, from, to] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::Split => {
            let v = a64(func, out, args[0]);
            let sep = a64(func, out, args[1]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::StrSplit), args: alloc::vec![v, sep] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::Join => {
            let sep = a64(func, out, args[0]);
            let lst = a64(func, out, args[1]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::StrJoin), args: alloc::vec![sep, lst] });
            store_into(func, out, r, t, MTy::I64);
        }
        // ---- collections ----
        B::Keys => {
            let d = a64(func, out, args[0]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::DictKeys), args: alloc::vec![d] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::Values => {
            let d = a64(func, out, args[0]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::DictValues), args: alloc::vec![d] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::MinList => {
            let l = a64(func, out, args[0]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::ListMin), args: alloc::vec![l] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::MaxList => {
            let l = a64(func, out, args[0]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::ListMax), args: alloc::vec![l] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::SetNew => {
            let l = a64(func, out, args[0]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::ListDistinct), args: alloc::vec![l] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::SetAdd => {
            let l = a64(func, out, args[0]);
            let v = a64(func, out, args[1]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::ListSetAdd), args: alloc::vec![l, v] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::SetUnion => {
            let a = a64(func, out, args[0]);
            let b = a64(func, out, args[1]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::ListSetUnion), args: alloc::vec![a, b] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::SetIntersection => {
            let a = a64(func, out, args[0]);
            let b = a64(func, out, args[1]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::ListSetInter), args: alloc::vec![a, b] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::SetDifference => {
            let a = a64(func, out, args[0]);
            let b = a64(func, out, args[1]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::ListSetDiff), args: alloc::vec![a, b] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::Count => {
            let l = a64(func, out, args[0]);
            let v = a64(func, out, args[1]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::ListCount), args: alloc::vec![l, v] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::Any => {
            let l = a64(func, out, args[0]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::ListAny), args: alloc::vec![l] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::All => {
            let l = a64(func, out, args[0]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::ListAll), args: alloc::vec![l] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::Pop => {
            let l = a64(func, out, args[0]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::ListPop), args: alloc::vec![l] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::DictPop => {
            let d = a64(func, out, args[0]);
            let k = a64(func, out, args[1]);
            let t = func.new_reg(MTy::I64);
            if args.len() > 2 {
                let dflt = a64(func, out, args[2]);
                out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::DictGetOr), args: alloc::vec![d, k, dflt] });
                let _rm = func.new_reg(MTy::I64);
                out.push(MInst::Call { dst: Some(_rm), callee: Callee::Runtime(Rt::DictRemove), args: alloc::vec![d, k] });
            } else {
                out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::DictPop), args: alloc::vec![d, k] });
            }
            store_into(func, out, r, t, MTy::I64);
        }
        B::DictUpdate => {
            let d = a64(func, out, args[0]);
            let o = a64(func, out, args[1]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::DictMerge), args: alloc::vec![d, o] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::SetDefault => {
            let d = a64(func, out, args[0]);
            let k = a64(func, out, args[1]);
            let dflt = a64(func, out, args[2]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::DictSetDefault), args: alloc::vec![d, k, dflt] });
            store_into(func, out, r, t, MTy::I64);
        }
        // ---- Result ----
        B::OkNew => {
            let v = a64(func, out, args[0]);
            let z = const_i64(func, out, 0);
            let one = const_i64(func, out, 1);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::ResNew), args: alloc::vec![z, one, v] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::ErrNew => {
            let v = a64(func, out, args[0]);
            let z = const_i64(func, out, 0);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::ResNew), args: alloc::vec![z, z, v] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::IsOk => emit_res_tag_test(func, out, r, args[0], 1),
        B::IsErr => emit_res_tag_test(func, out, r, args[0], 0),
        B::Unwrap | B::OkVal => emit_res_payload(func, out, r, args[0], true),
        B::UnwrapErr | B::ErrVal => emit_res_payload(func, out, r, args[0], false),
        B::UnwrapOr => {
            let rv = a64(func, out, args[0]);
            let dflt = a64(func, out, args[1]);
            let rp = handle_to_ptr(func, out, rv);
            let one = const_i64(func, out, 1);
            let va = func.new_reg(MTy::Ptr);
            out.push(MInst::Gep { dst: va, base: rp, idx: one, scale: 8 });
            let v = func.new_reg(MTy::I64);
            out.push(MInst::Load { dst: v, ty: MTy::I64, addr: va });
            let tag = func.new_reg(MTy::I64);
            out.push(MInst::Load { dst: tag, ty: MTy::I64, addr: rp });
            let ok = func.new_reg(MTy::I8);
            let one2 = const_i64(func, out, 1);
            out.push(MInst::Cmp { dst: ok, pred: MCmp::Eq, ty: MTy::I64, a: tag, b: one2 });
            let pick = func.new_reg(MTy::I64);
            out.push(MInst::Select { dst: pick, ty: MTy::I64, cond: ok, a: v, b: dflt });
            store_into(func, out, r, pick, MTy::I64);
        }
        B::FloorDiv => {
            let a = a64(func, out, args[0]);
            let b = a64(func, out, args[1]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::FloorDiv), args: alloc::vec![a, b] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::ToTuple => {
            // a tuple is just a list in the MIR value model
            let l = a64(func, out, args[0]);
            store_into(func, out, r, l, MTy::I64);
        }
        // Event-loop pump: only the SSA interpreter models microtasks; MIR targets treat it as
        // a no-op (returns 0 tasks drained).
        B::MicrotaskDrain => {
            let d = a64(func, out, r);
            out.push(MInst::Const { dst: d, ty: MTy::I64, val: 0 });
        }
        B::ProcAlive => {
            let p = a64(func, out, args[0]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::ProcAlive), args: alloc::vec![p] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::ProcExit => {
            let p = a64(func, out, args[0]);
            let rs = a64(func, out, args[1]);
            out.push(MInst::Call { dst: None, callee: Callee::Runtime(Rt::ProcExit), args: alloc::vec![p, rs] });
        }
        B::ProcExitKind => {
            let p = a64(func, out, args[0]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::ProcExitKind), args: alloc::vec![p] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::ProcYield => {
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::ProcYield), args: Vec::new() });
            store_into(func, out, r, t, MTy::I64);
        }
        B::ProcSchedulers => {
            let m = a64(func, out, args[0]);
            let v = a64(func, out, args[1]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::ProcSchedulers), args: alloc::vec![m, v] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::ProcLink | B::ProcMonitor | B::ProcTrapExit => {
            let p = a64(func, out, args[0]);
            let rt = match b { B::ProcLink => Rt::ProcLink, B::ProcMonitor => Rt::ProcMonitor, _ => Rt::ProcTrapExit };
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(rt), args: alloc::vec![p] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::RegexHasMatchRaw | B::CryptoHash => {
            let p = a64(func, out, args[0]);
            let tx = a64(func, out, args[1]);
            let rt = if b == B::RegexHasMatchRaw { Rt::RegexHasMatchRaw } else { Rt::CryptoHash };
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(rt), args: alloc::vec![p, tx] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::FloatSqrt | B::FloatExp | B::FloatLog | B::FloatSin | B::FloatCos => {
            let x = af64(func, out, args[0]);
            let rt = match b { B::FloatSqrt => Rt::FloatSqrt, B::FloatExp => Rt::FloatExp, B::FloatLog => Rt::FloatLog, B::FloatSin => Rt::FloatSin, _ => Rt::FloatCos };
            let t = func.new_reg(MTy::F64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(rt), args: alloc::vec![x] });
            store_into(func, out, r, t, MTy::F64);
        }
        B::StrParsePrefixNum => {
            let x = a64(func, out, args[0]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::StrParsePrefixNum), args: alloc::vec![x] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::StrCharCodeAt => {
            let sv = a64(func, out, args[0]);
            let iv = a64(func, out, args[1]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::StrCharCodeAt), args: alloc::vec![sv, iv] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::StrFromCharCode => {
            let cv = a64(func, out, args[0]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::StrFromCharCode), args: alloc::vec![cv] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::StrParsePrefixDouble => {
            let x = a64(func, out, args[0]);
            let t = func.new_reg(MTy::F64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::StrParsePrefixDouble), args: alloc::vec![x] });
            store_into(func, out, r, t, MTy::F64);
        }
        B::ToDouble => {
            let x = a64(func, out, args[0]);
            let t = func.new_reg(MTy::F64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::ToDouble), args: alloc::vec![x] });
            store_into(func, out, r, t, MTy::F64);
        }
        B::DartPow => {
            let a = a64(func, out, args[0]);
            let bv = a64(func, out, args[1]);
            let t = func.new_reg(MTy::F64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::DartPow), args: alloc::vec![a, bv] });
            store_into(func, out, r, t, MTy::F64);
        }
        B::NumFloor | B::NumCeil | B::NumRound => {
            let x = af64(func, out, args[0]);
            let rt = match b { B::NumFloor => Rt::NumFloor, B::NumCeil => Rt::NumCeil, _ => Rt::NumRound };
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(rt), args: alloc::vec![x] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::NumTrunc => {
            // Truncate toward zero: floor(x) when x >= 0, ceil(x) otherwise.
            let x = af64(func, out, args[0]);
            let z = func.new_reg(MTy::F64);
            out.push(MInst::Const { dst: z, ty: MTy::F64, val: 0 });
            let tf = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(tf), callee: Callee::Runtime(Rt::NumFloor), args: alloc::vec![x] });
            let tc = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(tc), callee: Callee::Runtime(Rt::NumCeil), args: alloc::vec![x] });
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::NumTrunc), args: alloc::vec![x] });
            let _ = (tf, tc);
            store_into(func, out, r, t, MTy::I64);
        }
        B::NumToStringAsFixed => {
            let v = af64(func, out, args[0]);
            let d = a64(func, out, args[1]);
            let t = func.new_reg(MTy::I64);
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(Rt::NumToStringAsFixed), args: alloc::vec![v, d] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::NumToStringAsPrecision | B::NumToStringAsExponential => {
            let v = af64(func, out, args[0]);
            let d = a64(func, out, args[1]);
            let t = func.new_reg(MTy::I64);
            let rt = if b == B::NumToStringAsPrecision { Rt::NumToStringAsPrecision } else { Rt::NumToStringAsExponential };
            out.push(MInst::Call { dst: Some(t), callee: Callee::Runtime(rt), args: alloc::vec![v, d] });
            store_into(func, out, r, t, MTy::I64);
        }
        B::KtMonitorWait | B::KtMonitorNotify => {
            // Lower to `ext/jvm/monitor-wait(J...)/(J...)` / `monitor-notify` so the JVM backend
            // emits real Object.wait/notify calls; other backends map the same foreign symbol
            // through their own `ext/...` bindings (the interpreter dispatches in jvm_extern).
            let av: Vec<VReg> = args.iter().map(|&a| a64(func, out, a)).collect();
            let (sym, ret) = if b == B::KtMonitorWait {
                (String::from("ext/jvm/monitor-wait(JJ)J"), MTy::I64)
            } else {
                (String::from("ext/jvm/monitor-notify(JJ)J"), MTy::I64)
            };
            if ret == MTy::Unit {
                out.push(MInst::Call { dst: None, callee: Callee::Foreign(sym), args: av });
            } else {
                let tmp = func.new_reg(ret);
                out.push(MInst::Call { dst: Some(tmp), callee: Callee::Foreign(sym), args: av });
                store_into(func, out, r, tmp, ret);
            }
        }
        B::JsonEncode | B::JsonDecode | B::Utf8Encode | B::Utf8Decode | B::Base64Encode | B::Base64Decode
        | B::RegexHasMatch | B::RegexFirstMatch | B::RegexAllMatches | B::DateIso8601 | B::UriParse
        | B::IoFileExists | B::IoFileRead | B::IoFileWrite | B::IoFileDelete | B::IoFileCopy | B::IoFileLength
        | B::IoFileLines | B::IoDirExists | B::IoDirCreate | B::IoDirDelete | B::IoDirTemp | B::IoDirList
        | B::IoPlatformOs | B::IoPlatformEnv | B::IoPlatformSep | B::IoSystemTemp
        | B::Base64UrlEncode | B::Base64UrlDecode | B::AsciiEncode | B::AsciiDecode | B::LineSplit | B::JsonEncodeIndent
        | B::DartNullStr | B::RegexMatchField | B::RegexStringMatch | B::RegexMatchPrefix | B::RegexReplace | B::RegexSplit | B::RegexNamedGroup | B::RegexMatchGroup
        | B::RegexMatches | B::NumToStringRadix | B::StrParseRadix | B::StrFormatJava
        | B::IoProcessRunSync | B::IoEnvMap | B::IoHttpBind | B::IoHttpAccept | B::IoHttpRequest
        | B::IoHttpClose | B::IoHttpClientClose | B::IoHttpConnWrite | B::IoHttpConnStatus | B::IoHttpConnClose | B::IoHttpNoop | B::IoHttpListen
        | B::IoServerSocketBind | B::IoServerSocketListen | B::IoServerSocketClose
        | B::IoSocketConnect | B::IoSocketListen | B::IoSocketWrite | B::IoSocketClose
        | B::IoDlOpen | B::IoDlLookup | B::IoFfiCallI32 | B::IoFfiCallI32x2 | B::IoFfiCallI64 | B::IoFfiCallI64x2 | B::IoFfiCallF64 | B::IoFfiCallF64x2
        | B::IoMemAlloc | B::IoMemRead | B::IoMemWrite | B::IoFfiCallPtr1 | B::IoFfiCallVoid1
        | B::IoBigIntFrom | B::IoBigIntToStr | B::IoBigIntOp | B::IoBigIntCmp | B::IoBigIntUnary
        | B::IoMemReadN | B::IoMemWriteN | B::IoMemReadF | B::IoMemWriteF | B::IoProcessStart
        | B::IoProcSpawn | B::IoProcStdin | B::IoProcCloseStdin | B::IoProcWait | B::IoProcKill
        | B::IoFfiCallGeneric | B::IoFfiClosure | B::IoFfiClosureClose | B::DartFinalizer
        | B::KtThreadSpawn | B::KtThreadJoin | B::KtThreadIsAlive | B::KtThreadStart
        | B::KtMonitorEnter | B::KtMonitorExit | B::KtThreadName | B::KtAtomicOp | B::KtDispatch | B::KtSleep | B::KtActiveWorkers | B::KtScheduleDelayed => {
            // These dart: library helpers are only modeled in the reference interpreter; other
            // backends fall back on the runtime's "not implemented" error.
            return Err(format!("mir: builtin {:?} not yet lowered", b));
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

/// Emit `dst = <closure handle reg> (args...)` through the uniform closure block layout.
fn emit_closure_call(
    func: &mut MFunc,
    out: &mut Vec<MInst>,
    dst: Option<VReg>,
    freg: hir::Reg,
    args: &[hir::Reg],
) {
    let clo = coerce(func, out, freg as VReg, MTy::I64);
    let mut av: Vec<VReg> = Vec::with_capacity(args.len());
    for &a in args {
        av.push(coerce(func, out, a as VReg, MTy::I64));
    }
    match dst {
        None => out.push(MInst::CallClosure { dst: None, clo, args: av }),
        Some(d) => {
            let td = func.ty_of(d).unwrap_or(MTy::I64);
            if td == MTy::I64 {
                out.push(MInst::CallClosure { dst: Some(d), clo, args: av });
            } else {
                let tmp = func.new_reg(MTy::I64);
                out.push(MInst::CallClosure { dst: Some(tmp), clo, args: av });
                out.push(MInst::Cast { dst: d, from: MTy::I64, to: td, src: tmp });
            }
        }
    }
}

/// `IsOk(res)`: load the tag word at res[0]; compare with `want`.
fn emit_res_tag_test(func: &mut MFunc, out: &mut Vec<MInst>, r: VReg, res_reg: hir::Reg, want: i64) {
    let rv = as_i64(func, out, res_reg);
    let rp = handle_to_ptr(func, out, rv);
    let tag = func.new_reg(MTy::I64);
    out.push(MInst::Load { dst: tag, ty: MTy::I64, addr: rp });
    let w = const_i64(func, out, want);
    let eq = func.new_reg(MTy::I8);
    out.push(MInst::Cmp { dst: eq, pred: MCmp::Eq, ty: MTy::I64, a: tag, b: w });
    let outv = func.new_reg(MTy::I64);
    out.push(MInst::Cast { dst: outv, from: MTy::I8, to: MTy::I64, src: eq });
    store_into(func, out, r, outv, MTy::I64);
}

/// `Unwrap(res)`: if tag==1 return payload else 0.
fn emit_res_payload(func: &mut MFunc, out: &mut Vec<MInst>, r: VReg, res_reg: hir::Reg, want_ok: bool) {
    let rv = as_i64(func, out, res_reg);
    let rp = handle_to_ptr(func, out, rv);
    let tag = func.new_reg(MTy::I64);
    out.push(MInst::Load { dst: tag, ty: MTy::I64, addr: rp });
    let one = const_i64(func, out, 1);
    let va = func.new_reg(MTy::Ptr);
    out.push(MInst::Gep { dst: va, base: rp, idx: one, scale: 8 });
    let v = func.new_reg(MTy::I64);
    out.push(MInst::Load { dst: v, ty: MTy::I64, addr: va });
    let want = const_i64(func, out, if want_ok { 1 } else { 0 });
    let eq = func.new_reg(MTy::I8);
    out.push(MInst::Cmp { dst: eq, pred: MCmp::Eq, ty: MTy::I64, a: tag, b: want });
    let zero = const_i64(func, out, 0);
    let pick = func.new_reg(MTy::I64);
    out.push(MInst::Select { dst: pick, ty: MTy::I64, cond: eq, a: v, b: zero });
    store_into(func, out, r, pick, MTy::I64);
}
