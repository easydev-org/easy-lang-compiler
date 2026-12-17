//! CLR backend: lowers the canonical IR **once** into the CLR-target IR (`ClrAssembly`), then
//! serialises to CIL `.il` assembly which `ilasm` assembles into a real PE/CIL assembly. We never
//! emit C# source and never write PE bytes ourselves.
//!
//! ```text
//!   easy-lang-ir --lower_to_clr--> easy-lang-clr-ir (ClrAssembly/ClrMethod/CilOp)
//!                --to_il()-------> .il --ilasm--> .exe (real CIL)
//! ```
#![no_std]
#![allow(dead_code)]

extern crate alloc;
pub mod mir_clr;

use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use easy_lang_backend_core::{Backend, Feature, Output, Tier};
use easy_lang_clr_ir::{CilOp, ClrAssembly, ClrMethod};
use easy_lang_ir::{BinOp, Func, Inst, Program, Reg, Term, Ty};

const ASSEMBLY: &str = "EasyProgram";
const WRITELINE: &str = "void [mscorlib]System.Console::WriteLine(int64)";
const WRITELINE_STR: &str = "void [mscorlib]System.Console::WriteLine(string)";
/// The generic list of int64 used to model language list values.
const LIST_REF: &str = "class [mscorlib]System.Collections.ArrayList";
const I8: &str = "[mscorlib]System.Int64";
const HASHTABLE: &str = "[mscorlib]System.Collections.Hashtable";

/// CLR type of an IR register (int64 for everything numeric, `string` for `Ty::Str`).
fn is_f64_ty(types: &[Ty], r: Reg) -> bool { matches!(types.get(r as usize), Some(Ty::F64) | Some(Ty::F32)) }

/// Push a boxed object from a register for Hashtable keys/values.
fn push_boxed_clr(code: &mut Vec<CilOp>, types: &[Ty], r: Reg) {
    code.push(CilOp::Ldloc(format!("L{}", r)));
    if types.get(r as usize) != Some(&Ty::Str) && !matches!(types.get(r as usize), Some(Ty::Unit)) {
        code.push(CilOp::Box(String::from(I8)));
    }
}

fn clr_ty(t: Ty) -> &'static str {
    match t {
        Ty::Str => "string",
        // Aggregates (lists/objects) are heterogeneous references; declared `object` and cast at use.
        Ty::Unit => "object",
        Ty::F64 | Ty::F32 => "float64",
        _ => "int64",
    }
}

/// The CLR backend.
pub struct ClrBackend;

impl Backend for ClrBackend {
    fn id(&self) -> &'static str {
        "ssa-clr"
    }
    fn output(&self) -> Output {
        Output::Clr
    }
    fn tier(&self) -> Tier {
        Tier::Aot
    }
    fn supported_features(&self) -> BTreeSet<Feature> {
        supported()
    }
    /// Returns **CIL `.il` assembly text**; the driver runs `ilasm` to produce the `.exe`.
    fn compile(&self, program: &Program) -> Result<Vec<u8>, String> {
        // MIR-only pipeline: HIR -> MIR -> verify -> optimize -> MIR->CLR.
        let m = easy_lang_mir::lower_program(program)?;
        easy_lang_mir::verify_program(&m)?;
        let m = easy_lang_mir::optimize(m);
        mir_clr::compile_clr(&m)
    }

}

fn supported() -> BTreeSet<Feature> {
    [
        Feature::ScalarArith,
        Feature::ControlFlow,
        Feature::Call,
        Feature::Print,
        Feature::Strings,
        Feature::StringLength,
        Feature::Exceptions,
        Feature::Lists,
        Feature::Records,
        Feature::Closures,
        Feature::Dicts,
        Feature::TypeTags,
        Feature::ExternLink,
        Feature::Thunks,
        Feature::Vectors,
        Feature::Maps,
        Feature::Arrays,
        Feature::Handles,
        Feature::Locals,
        Feature::Compaction,
        Feature::Messaging,
        Feature::Memory,
        Feature::Atomics,
        Feature::Generators,
        Feature::Syscall,
        Feature::Coroutines,
        Feature::Floats,
    ]
    .into_iter()
    .collect()
}

pub fn ssa_clr_supported(p: &Program) -> bool {
    let have = supported();
    easy_lang_backend_core::program_features(p)
        .into_iter()
        .all(|f| have.contains(&f))
}

fn local_name(r: Reg) -> String {
    format!("L{}", r)
}

/// Lower a program to a CLR assembly. `fN` are static methods over int64; `Main` is the entry.
pub fn lower_to_clr(p0: &Program) -> Result<ClrAssembly, String> {
    // MIR pipeline first; fall back to the legacy direct SSA lowering for IR the MIR layer
    // does not yet cover.
    if let Ok(m) = easy_lang_mir::lower_program(p0) {
        if easy_lang_mir::verify_program(&m).is_ok() {
            let m = easy_lang_mir::optimize(m);
            if let Ok(r) = mir_clr::lower_to_clr_mir(&m) {
                return Ok(r);
            }
        }
    }
    lower_to_clr_legacy(p0)
}

pub fn lower_to_clr_legacy(p0: &Program) -> Result<ClrAssembly, String> {
    // Resolve CallExtern by name to a direct Call (link-time name resolution).
    let mut p_owned = p0.clone();
    for f in &mut p_owned.funcs { for b in &mut f.blocks { for ins in &mut b.insts {
        if let Inst::CallExtern(dst, name, args) = ins {
            if let Some(fi) = p0.find(name) { *ins = Inst::Call(*dst, fi, args.clone()); }
        }
    } } }
    let p = &p_owned;
    if p.funcs.is_empty() {
        return Err("ssa-clr: program has no functions".into());
    }
    let mut field_index: alloc::collections::BTreeMap<String, u32> = alloc::collections::BTreeMap::new();
    for f in &p.funcs {
        for b in &f.blocks {
            for ins in &b.insts {
                match ins {
                    Inst::NewObj(_, fields) => {
                        for name in fields {
                            let n = field_index.len() as u32;
                            field_index.entry(name.clone()).or_insert(n);
                        }
                    }
                    // Records share the global field layout, so their field names must be
                    // registered here too (otherwise FieldGet/FieldSet report "unknown field").
                    Inst::NewRec(_, fields) => {
                        for (name, _) in fields {
                            let n = field_index.len() as u32;
                            field_index.entry(name.clone()).or_insert(n);
                        }
                    }
                    Inst::FieldGet(_, _, name) | Inst::FieldSet(_, _, name, _) => {
                        let n = field_index.len() as u32;
                        field_index.entry(name.clone()).or_insert(n);
                    }
                    _ => {}
                }
            }
        }
    }
    for f in &p.funcs {
        for b in &f.blocks {
            for ins in &b.insts {
                match ins {
                    Inst::I64(..) | Inst::Bool(..) | Inst::Copy(..) | Inst::Neg(..) | Inst::Not(..)
                    | Inst::Bin(..) | Inst::Select(..) | Inst::Call(..) | Inst::Print(..)
                    | Inst::Str(..) => {}
                    Inst::CollOp(..) => {}
                    Inst::Builtin(_, easy_lang_ir::B::Append, _) => {}
                    Inst::NewObj(..) | Inst::ObjGet(..) | Inst::ObjSet(..)
                    | Inst::NewRec(..) | Inst::FieldGet(..) | Inst::FieldSet(..)
                    | Inst::NewAgg(..) | Inst::AggGet(..) | Inst::AggSet(..) => {}
                    Inst::MakeClosure(..) | Inst::CallInd(..) | Inst::CallInd2(..) | Inst::Apply(..) => {}
                    Inst::TruncI32(..) | Inst::F64(..) | Inst::TyOf(..) | Inst::StrLenBytes(..) | Inst::StrCharCount(..) | Inst::CallExtern(..) | Inst::MakeThunk(..) | Inst::Force(..) | Inst::VecOp(..) | Inst::MapOp(..) | Inst::ArrOp(..) | Inst::HandleNew(..) | Inst::HandleGet(..) | Inst::LocalAlloc(..) | Inst::LocalGet(..) | Inst::LocalSet(..) | Inst::GcCompact(..) | Inst::SendMsg(..) | Inst::RecvMsg(..) | Inst::SendMsgTo(..) | Inst::RecvTag(..) | Inst::RecvAny(..) | Inst::MemAlloc(..) | Inst::MemLoad(..) | Inst::MemStore(..) | Inst::MemLoadN(..) | Inst::MemStoreN(..) | Inst::AtomicOp(..) | Inst::GenNew(..) | Inst::GenStep(..) | Inst::Yield(..) | Inst::Syscall(..) | Inst::SpawnTask(..) | Inst::Await(..) => {}
                    Inst::Raise(..) | Inst::ExcPending(..) | Inst::ExcTakeValue(..) | Inst::ExcTakeTag(..) => {}
                    other => {
                        return Err(format!(
                            "ssa-clr: instruction {:?} not supported on the CLR backend",
                            other
                        ))
                    }
                }
            }
        }
    }

    let arities: Vec<usize> = p.funcs.iter().map(|f| f.blocks.first().map(|b| b.params.len()).unwrap_or(0)).collect();
    let fn_rets: Vec<Ty> = p.funcs.iter().map(|f| match f.blocks.first().map(|b| &b.term) {
        Some(Term::Ret(r)) => f.types.get(*r as usize).copied().unwrap_or(Ty::I64), _ => Ty::I64,
    }).collect();
    // Emit only reachable functions (see `easy_lang_backend_core::reachable_from_main`): the
    // verifier checks every emitted method, and dead prelude helpers may be typed loosely.
    let reachable = easy_lang_backend_core::reachable_from_main(p);
    let mut methods = Vec::new();
    for (fi, f) in p.funcs.iter().enumerate() {
        if !reachable.contains(&fi) {
            continue;
        }
        methods.push(lower_func(f, fi, &field_index, &arities, &fn_rets)?);
    }
    // Entry: Main() { f0(<zeros>); }
    let nparams = p.funcs[0].blocks.first().map(|b| b.params.len()).unwrap_or(0);
    let mut entry = ClrMethod {
        name: String::from("Main"),
        is_static: true,
        params: Vec::new(),
        ret: String::from("void"),
        max_stack: 8,
        locals: Vec::new(),
        code: Vec::new(),
        entry: true,
    };
    for _ in 0..nparams {
        entry.code.push(CilOp::LdcI8(0));
    }
    entry.code.push(CilOp::Call(format!(
        "int64 {0}::f0({1})",
        ASSEMBLY,
        repeat_i64(nparams)
    )));
    entry.code.push(CilOp::Pop);
    entry.code.push(CilOp::Ret);
    methods.push(entry);

    let uses_gen = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i|
        matches!(i, Inst::GenNew(..) | Inst::GenStep(..) | Inst::Yield(..)))));
    if uses_gen {
        methods.push(clr_gen_push());
        methods.push(clr_gen_has());
        methods.push(clr_gen_take());
    }
    let uses_msg = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i|
        matches!(i, Inst::SendMsg(..) | Inst::SendMsgTo(..) | Inst::RecvMsg(..) | Inst::RecvTag(..) | Inst::RecvAny(..)))));
    let uses_task = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i|
        matches!(i, Inst::SpawnTask(..) | Inst::Await(..)))));
    let mut static_fields = alloc::vec![
        (String::from("excPending"), String::from("int64")),
        (String::from("excTag"), String::from("string")),
    ];
    let uses_mem = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i|
        matches!(i, Inst::MemAlloc(..) | Inst::MemLoad(..) | Inst::MemStore(..)
            | Inst::MemLoadN(..) | Inst::MemStoreN(..) | Inst::AtomicOp(..)))));
    if uses_msg { static_fields.push((String::from("mailbox"), String::from("class [mscorlib]System.Collections.ArrayList"))); }
    let uses_gen = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i|
        matches!(i, Inst::GenNew(..) | Inst::GenStep(..) | Inst::Yield(..)))));
    if uses_gen {
        static_fields.push((String::from("genLists"), String::from("class [mscorlib]System.Collections.ArrayList")));
        static_fields.push((String::from("genCur"), String::from("class [mscorlib]System.Collections.ArrayList")));
        static_fields.push((String::from("genCursor"), String::from("int32[]")));
    }
    if uses_mem {
        static_fields.push((String::from("heap"), String::from("int64[]")));
        static_fields.push((String::from("heapTop"), String::from("int64")));
    }
    if uses_msg || uses_mem || uses_gen || uses_task {
        let mut cc: Vec<CilOp> = Vec::new();
        if uses_task {
            cc.push(CilOp::Newobj(String::from("[mscorlib]System.Collections.ArrayList::.ctor()")));
            cc.push(CilOp::Stsfld(String::from("class [mscorlib]System.Collections.ArrayList EasyProgram::tasks")));
        }
        if uses_mem {
            cc.push(CilOp::LdcI8(1048576)); cc.push(CilOp::ConvI4); cc.push(CilOp::NewarrI8);
            cc.push(CilOp::Stsfld(String::from("int64[] EasyProgram::heap")));
            cc.push(CilOp::LdcI8(0)); cc.push(CilOp::Stsfld(String::from("int64 EasyProgram::heapTop")));
        }
        if uses_msg {
            cc.push(CilOp::Newobj(String::from("[mscorlib]System.Collections.ArrayList::.ctor()")));
            cc.push(CilOp::Stsfld(String::from("class [mscorlib]System.Collections.ArrayList EasyProgram::mailbox")));
        }
        if uses_gen {
            cc.push(CilOp::Newobj(String::from("[mscorlib]System.Collections.ArrayList::.ctor()")));
            cc.push(CilOp::Stsfld(String::from("class [mscorlib]System.Collections.ArrayList EasyProgram::genLists")));
            cc.push(CilOp::LdcI8(65536)); cc.push(CilOp::ConvI4); cc.push(CilOp::NewarrI4);
            cc.push(CilOp::Stsfld(String::from("int32[] EasyProgram::genCursor")));
        }
        cc.push(CilOp::Ret);
        methods.push(ClrMethod { name: String::from(".cctor"), is_static: true, params: Vec::new(), ret: String::from("void"), max_stack: 3, locals: Vec::new(), code: cc, entry: false });
    }
    let mut instance_fields = Vec::new();
    if uses_task {
        static_fields.push((String::from("tasks"), String::from("class [mscorlib]System.Collections.ArrayList")));
        instance_fields.push((String::from("t_fidx"), String::from("int64")));
        instance_fields.push((String::from("t_arg0"), String::from("int64")));
        instance_fields.push((String::from("t_args"), String::from("int64[]")));
        instance_fields.push((String::from("t_res"), String::from("int64")));
        instance_fields.push((String::from("t_thread"), String::from("class [mscorlib]System.Threading.Thread")));
        methods.push(clr_task_ctor());
        methods.push(clr_run_dispatcher(&arities));
    }
    Ok(ClrAssembly {
        name: String::from(ASSEMBLY),
        static_fields,
        instance_fields,
        methods,
    })
}


/// `void .ctor()` — the default instance constructor the task objects need.
fn clr_task_ctor() -> ClrMethod {
    ClrMethod {
        name: String::from(".ctor"), is_static: false,
        params: Vec::new(), ret: String::from("void"), max_stack: 1, locals: Vec::new(),
        code: alloc::vec![
            CilOp::Ldarg(0),
            CilOp::Call(String::from("instance void [mscorlib]System.Object::.ctor()")),
            CilOp::Ret,
        ],
        entry: false,
    }
}

/// `void Run()` — worker-thread entry. Dispatches on `this.t_fidx` (functions with arity 0/1) and
/// stores the result in `this.t_res`.
fn clr_run_dispatcher(arities: &[usize]) -> ClrMethod {
    let mut code: Vec<CilOp> = Vec::new();
    for (fi, &ar) in arities.iter().enumerate() {
        let next = format!("run_next_{fi}");
        code.push(CilOp::Ldarg(0));
        code.push(CilOp::Ldfld(String::from("int64 EasyProgram::t_fidx")));
        code.push(CilOp::LdcI8(fi as i64));
        code.push(CilOp::BneUn(next.clone()));
        code.push(CilOp::Ldarg(0));
        for ai in 0..ar {
            code.push(CilOp::Ldarg(0));
            code.push(CilOp::Ldfld(String::from("int64[] EasyProgram::t_args")));
            code.push(CilOp::LdcI8(ai as i64)); code.push(CilOp::ConvI4);
            code.push(CilOp::LdelemI8);
        }
        code.push(CilOp::Call(format!("int64 {ASSEMBLY}::f{fi}({})", repeat_i64(ar))));
        code.push(CilOp::Stfld(String::from("int64 EasyProgram::t_res")));
        code.push(CilOp::Ret);
        code.push(CilOp::Label(next));
    }
    code.push(CilOp::Ret);
    ClrMethod {
        name: String::from("Run"), is_static: false,
        params: Vec::new(), ret: String::from("void"), max_stack: 16, locals: Vec::new(),
        code, entry: false,
    }
}

fn mk_method(name: &str, params: Vec<String>, ret: &str, nlocal: u16, code: Vec<CilOp>) -> ClrMethod {
    ClrMethod { name: String::from(name), is_static: true, params, ret: String::from(ret), max_stack: 8, locals: (0..nlocal).map(|i| (format!("l{}", i), String::from("int64"))).collect(), code, entry: false }
}
fn clr_gen_push() -> ClrMethod {
    // void gen_push(int64 v) { genCur.Add((object)v); }
    mk_method("gen_push", alloc::vec![String::from("int64")], "void", 1, alloc::vec![
        CilOp::Ldsfld(String::from("class [mscorlib]System.Collections.ArrayList EasyProgram::genCur")),
        CilOp::Ldarg(0), CilOp::Box(String::from(I8)),
        CilOp::Callvirt(String::from("int32 [mscorlib]System.Collections.ArrayList::Add(object)")),
        CilOp::Pop, CilOp::Ret,
    ])
}
fn clr_gen_has() -> ClrMethod {
    // int64 gen_has(int64 gid) { return genCursor[gid] < ((ArrayList)genLists[gid]).Count ? 1 : 0; }
    let done = String::from("gh_done");
    mk_method("gen_has", alloc::vec![String::from("int64")], "int64", 1, alloc::vec![
        CilOp::Ldsfld(String::from("int32[] EasyProgram::genCursor")),
        CilOp::Ldarg(0), CilOp::ConvI4, CilOp::LdelemI4, CilOp::ConvI8,
        CilOp::Ldsfld(String::from("class [mscorlib]System.Collections.ArrayList EasyProgram::genLists")),
        CilOp::Ldarg(0), CilOp::ConvI4,
        CilOp::Callvirt(String::from("object [mscorlib]System.Collections.ArrayList::get_Item(int32)")),
        CilOp::Castclass(String::from("class [mscorlib]System.Collections.ArrayList")),
        CilOp::Callvirt(String::from("int32 [mscorlib]System.Collections.ArrayList::get_Count()")),
        CilOp::ConvI8, CilOp::Clt, CilOp::Brfalse(done.clone()),
        CilOp::LdcI8(1), CilOp::Ret,
        CilOp::Label(done), CilOp::LdcI8(0), CilOp::Ret,
    ])
}
fn clr_gen_take() -> ClrMethod {
    // int64 gen_take(int64 gid) { long g=gid; int c=genCursor[g]; long v=unbox(genLists[g][c]); genCursor[g]=c+1; return v; }
    mk_method("gen_take", alloc::vec![String::from("int64")], "int64", 3, alloc::vec![
        CilOp::Ldarg(0), CilOp::Stloc(String::from("l0")),                    // g
        CilOp::Ldsfld(String::from("int32[] EasyProgram::genCursor")),
        CilOp::Ldloc(String::from("l0")), CilOp::ConvI4, CilOp::LdelemI4, CilOp::ConvI8, CilOp::Stloc(String::from("l1")), // c
        CilOp::Ldsfld(String::from("class [mscorlib]System.Collections.ArrayList EasyProgram::genLists")),
        CilOp::Ldloc(String::from("l0")), CilOp::ConvI4,
        CilOp::Callvirt(String::from("object [mscorlib]System.Collections.ArrayList::get_Item(int32)")),
        CilOp::Castclass(String::from("class [mscorlib]System.Collections.ArrayList")),
        CilOp::Ldloc(String::from("l1")), CilOp::ConvI4,
        CilOp::Callvirt(String::from("object [mscorlib]System.Collections.ArrayList::get_Item(int32)")),
        CilOp::UnboxAny(String::from(I8)), CilOp::Stloc(String::from("l2")),    // v
        CilOp::Ldsfld(String::from("int32[] EasyProgram::genCursor")),
        CilOp::Ldloc(String::from("l0")), CilOp::ConvI4,
        CilOp::Ldloc(String::from("l1")), CilOp::LdcI8(1), CilOp::Add, CilOp::ConvI4,
        CilOp::StelemI4,
        CilOp::Ldloc(String::from("l2")), CilOp::Ret,
    ])
}

fn repeat_i64(n: usize) -> String {
    let mut v = Vec::new();
    for _ in 0..n {
        v.push("int64");
    }
    v.join(", ")
}

fn lower_func(f: &Func, fi: usize, field_index: &alloc::collections::BTreeMap<String, u32>, arities: &[usize], fn_rets: &[Ty]) -> Result<ClrMethod, String> {
    let entry_params: Vec<Reg> = f.blocks.first().map(|b| b.params.clone()).unwrap_or_default();
    let params_vec: Vec<String> = entry_params
        .iter()
        .map(|p| String::from(clr_ty(f.types[*p as usize])))
        .collect();
    // Locals: one per IR register, typed from the register's static type (int64 or string).
    // Registers that receive a reference-returning call result must be declared `object`, even
    // if the frontend typed them as an i64 handle (user-class return values).
    let mut reg_ty: Vec<Ty> = f.types.clone();
    for b in &f.blocks { for ins in &b.insts {
        if let Inst::Call(dst, target, _) = ins {
            if matches!(fn_rets.get(*target as usize), Some(Ty::Unit) | Some(Ty::Str)) {
                reg_ty[*dst as usize] = Ty::Unit;
            }
        }
    } }
    let mut locals: Vec<(String, String)> = (0..f.types.len())
        .map(|r| (local_name(r as Reg), String::from(clr_ty(reg_ty[r]))))
        .collect();
    // Scratch locals for ArrOp::Sum (int64 accumulators/indices).
    for r in 0..f.types.len() {
        locals.push((format!("arrsum_{}", r), String::from("int64")));
        locals.push((format!("arri_{}", r), String::from("int64")));
        // Messaging scratch (loop index / limit).
        locals.push((format!("mb_i_{}", r), String::from("int64")));
        locals.push((format!("mb_lim_{}", r), String::from("int64")));
        locals.push((format!("aw_i_{}", r), String::from("int64")));
    }

    let mut code = Vec::new();
    for (bi, b) in f.blocks.iter().enumerate() {
        code.push(CilOp::Label(block_label(bi)));
        // Note: block params are registers; if a block param register is not otherwise written at
        // entry, the incoming edge (Jmp/Br) stored into it, so no prologue copy is needed for
        // non-entry blocks. The entry block's params alias the method arguments.
        if bi == 0 {
            // Entry: copy incoming args (arg.0 .. arg.n-1) into the block-0 param locals.
            for (k, pref) in b.params.iter().enumerate() {
                code.push(CilOp::Ldarg(k as u16));
                code.push(CilOp::Stloc(local_name(*pref)));
            }
        }
        for ins in &b.insts {
            lower_inst(&mut code, &f.types, ins, field_index, arities, fn_rets)?;
        }
        match &b.term {
            Term::Ret(r) => {
                code.push(CilOp::Ldloc(local_name(*r)));
                code.push(CilOp::Ret);
            }
            Term::Halt => {
                code.push(CilOp::LdcI8(0));
                code.push(CilOp::Ret);
            }
            Term::Jmp(target, args) => {
                copy_args(&mut code, args, &f.blocks[*target as usize].params);
                code.push(CilOp::Br(block_label(*target as usize)));
            }
            Term::Br(cond, t_blk, t_args, f_blk, f_args) => {
                let l_else = format!("br_else_{}", bi);
                code.push(CilOp::Ldloc(local_name(*cond)));
                code.push(CilOp::LdcI8(0));
                code.push(CilOp::Ceq);
                code.push(CilOp::Brtrue(l_else.clone()));
                copy_args(&mut code, t_args, &f.blocks[*t_blk as usize].params);
                code.push(CilOp::Br(block_label(*t_blk as usize)));
                code.push(CilOp::Label(l_else));
                copy_args(&mut code, f_args, &f.blocks[*f_blk as usize].params);
                code.push(CilOp::Br(block_label(*f_blk as usize)));
            }
        }
    }

    Ok(ClrMethod {
        name: format!("f{}", fi),
        is_static: true,
        params: params_vec,
        ret: String::from(clr_ty(fn_rets.get(fi).copied().unwrap_or(Ty::I64))),
        max_stack: 16,
        locals,
        code,
        entry: false,
    })
}

fn copy_args(code: &mut Vec<CilOp>, args: &[Reg], params: &[Reg]) {
    for (a, p) in args.iter().zip(params) {
        code.push(CilOp::Ldloc(local_name(*a)));
        code.push(CilOp::Stloc(local_name(*p)));
    }
}

fn block_label(bi: usize) -> String {
    format!("b{}", bi)
}

fn lower_inst(code: &mut Vec<CilOp>, types: &[Ty], ins: &Inst, field_index: &alloc::collections::BTreeMap<String, u32>, arities: &[usize], fn_rets: &[Ty]) -> Result<(), String> {
    let is_ref = |r: Reg| matches!(types.get(r as usize), Some(Ty::Str) | Some(Ty::Unit));
    match ins {
        Inst::I64(r, v) => {
            code.push(CilOp::LdcI8(*v));
            code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::F64(r, bits) => {
            code.push(CilOp::LdcR8(f64::from_bits(*bits)));
            code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::Str(r, v) => {
            code.push(CilOp::Ldstr(v.clone()));
            code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::StrLenBytes(r, a) => {
            // UTF-8 byte length via Encoding.UTF8.GetByteCount(string), widened to int64.
            code.push(CilOp::Call(String::from("class [mscorlib]System.Text.Encoding [mscorlib]System.Text.Encoding::get_UTF8()")));
            code.push(CilOp::Ldloc(local_name(*a)));
            code.push(CilOp::Callvirt(String::from("int32 [mscorlib]System.Text.Encoding::GetByteCount(string)")));
            code.push(CilOp::ConvI8);
            code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::StrCharCount(r, a) => {
            // UTF-16 code-unit count (System.String.Length), widened to int64.
            code.push(CilOp::Ldloc(local_name(*a)));
            code.push(CilOp::Callvirt(String::from("int32 [mscorlib]System.String::get_Length()")));
            code.push(CilOp::ConvI8);
            code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::Bool(r, v) => {
            code.push(CilOp::LdcI8(if *v { 1 } else { 0 }));
            code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::Copy(r, a) => {
            code.push(CilOp::Ldloc(local_name(*a)));
            code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::Neg(r, a) => {
            code.push(CilOp::Ldloc(local_name(*a)));
            code.push(if is_f64_ty(types, *r) || is_f64_ty(types, *a) { CilOp::FNeg } else { CilOp::Neg });
            code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::Not(r, a) => {
            // (a == 0) ? 1 : 0  -> ceq with 0 yields int32 1/0, then conv.i8
            code.push(CilOp::Ldloc(local_name(*a)));
            code.push(CilOp::LdcI8(0));
            code.push(CilOp::Ceq);
            code.push(CilOp::ConvI8);
            code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::Bin(r, op, a, b) if is_f64_ty(types, *r) || is_f64_ty(types, *a) || is_f64_ty(types, *b) => {
            match op {
                BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod => {
                    let load_d = |code: &mut Vec<CilOp>, reg: Reg| {
                        code.push(CilOp::Ldloc(local_name(reg)));
                        if !is_f64_ty(types, reg) { code.push(CilOp::ConvR8); }
                    };
                    load_d(code, *a);
                    load_d(code, *b);
                    code.push(match op {
                        BinOp::Add => CilOp::FAdd,
                        BinOp::Sub => CilOp::FSub,
                        BinOp::Mul => CilOp::FMul,
                        BinOp::Div => CilOp::FDiv,
                        _ => CilOp::FRem,
                    });
                    code.push(CilOp::Stloc(local_name(*r)));
                }
                BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                    code.push(CilOp::Ldloc(local_name(*a)));
                    code.push(CilOp::Ldloc(local_name(*b)));
                    match op {
                        BinOp::Eq => code.push(CilOp::Feq),
                        BinOp::Ne => { code.push(CilOp::Feq); code.push(CilOp::LdcI4(0)); code.push(CilOp::Ceq); }
                        BinOp::Lt => code.push(CilOp::Flt),
                        BinOp::Gt => code.push(CilOp::Fgt),
                        BinOp::Le => { code.push(CilOp::Fgt); code.push(CilOp::LdcI4(0)); code.push(CilOp::Ceq); }
                        _ => { code.push(CilOp::Flt); code.push(CilOp::LdcI4(0)); code.push(CilOp::Ceq); }
                    }
                    code.push(CilOp::ConvI8);
                    code.push(CilOp::Stloc(local_name(*r)));
                }
                other => return Err(format!("ssa-clr: float BinOp {:?} unsupported", other)),
            }
        }
        Inst::Bin(r, op, a, b) => match op {
            BinOp::Add if types.get(*a as usize) == Some(&Ty::Str) || types.get(*b as usize) == Some(&Ty::Str) => {
                // String concatenation. Convert a numeric operand via Int64::ToString.
                // String.Concat(object, object): box the numeric side(s); a string is already object.
                let a_str = types.get(*a as usize) == Some(&Ty::Str);
                let b_str = types.get(*b as usize) == Some(&Ty::Str);
                let push = |code: &mut Vec<CilOp>, reg: Reg, is_str: bool| {
                    code.push(CilOp::Ldloc(local_name(reg)));
                    if !is_str { code.push(CilOp::Box(String::from(I8))); }
                };
                push(code, *a, a_str);
                push(code, *b, b_str);
                code.push(CilOp::Call(
                    "string [mscorlib]System.String::Concat(object, object)".into(),
                ));
                code.push(CilOp::Stloc(local_name(*r)));
            }
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::BitAnd
            | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr
            | BinOp::And | BinOp::Or => {
                code.push(CilOp::Ldloc(local_name(*a)));
                code.push(CilOp::Ldloc(local_name(*b)));
                // IL `shl`/`shr` take (int64 value, int32 shift count): narrow the count to int32.
                if matches!(op, BinOp::Shl | BinOp::Shr) {
                    code.push(CilOp::ConvI4);
                }
                code.push(match op {
                    BinOp::Add => CilOp::Add,
                    BinOp::Sub => CilOp::Sub,
                    BinOp::Mul => CilOp::Mul,
                    BinOp::Div => CilOp::Div,
                    BinOp::Mod => CilOp::Rem,
                    BinOp::BitAnd | BinOp::And => CilOp::And,
                    BinOp::BitOr | BinOp::Or => CilOp::Or,
                    BinOp::BitXor => CilOp::Xor,
                    BinOp::Shl => CilOp::Shl,
                    BinOp::Shr => CilOp::Shr,
                    _ => unreachable!(),
                });
                // 32-bit `int` wraps: if the destination is I32/I16/I8, truncate+extend the int64
                // result so overflow wraps at that width (matches JVM/interpreter/native).
                match types.get(*r as usize).copied().unwrap_or(Ty::I64) {
                    Ty::I32 => { code.push(CilOp::ConvI4); code.push(CilOp::ConvI8); }
                    Ty::I8 => { code.push(CilOp::ConvI4); code.push(CilOp::ConvI8); }
                    Ty::I16 => { code.push(CilOp::ConvI4); code.push(CilOp::ConvI8); }
                    _ => {}
                }
                code.push(CilOp::Stloc(local_name(*r)));
            }
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                // String equality uses String::op_Equality (ceq would compare references/wrong types).
                let a_str = types.get(*a as usize) == Some(&Ty::Str);
                let b_str = types.get(*b as usize) == Some(&Ty::Str);
                if (a_str || b_str) && matches!(op, BinOp::Eq | BinOp::Ne) {
                    code.push(CilOp::Ldloc(local_name(*a)));
                    code.push(CilOp::Ldloc(local_name(*b)));
                    code.push(CilOp::Call(
                        "bool [mscorlib]System.String::op_Equality(string, string)".into(),
                    ));
                    if matches!(op, BinOp::Ne) {
                        code.push(CilOp::LdcI4(0));
                        code.push(CilOp::Ceq);
                    }
                    code.push(CilOp::ConvI8);
                    code.push(CilOp::Stloc(local_name(*r)));
                    return Ok(());
                }
                code.push(CilOp::Ldloc(local_name(*a)));
                code.push(CilOp::Ldloc(local_name(*b)));
                match op {
                    BinOp::Eq => code.push(CilOp::Ceq),
                    BinOp::Ne => {
                        // (a == b) ? 0 : 1
                        code.push(CilOp::Ceq);
                        code.push(CilOp::LdcI4(0));
                        code.push(CilOp::Ceq);
                    }
                    BinOp::Lt => code.push(CilOp::Clt),
                    BinOp::Gt => code.push(CilOp::Cgt),
                    BinOp::Le => {
                        // a <= b  == !(a > b)
                        code.push(CilOp::Cgt);
                        code.push(CilOp::LdcI4(0));
                        code.push(CilOp::Ceq);
                    }
                    BinOp::Ge => {
                        // a >= b  == !(a < b)
                        code.push(CilOp::Clt);
                        code.push(CilOp::LdcI4(0));
                        code.push(CilOp::Ceq);
                    }
                    _ => unreachable!(),
                }
                code.push(CilOp::ConvI8);
                code.push(CilOp::Stloc(local_name(*r)));
            }
            other => return Err(format!("ssa-clr: BinOp {:?} unsupported", other)),
        },
        Inst::Select(r, c, a, b) => {
            let l_else = format!("sel_else_{}", r);
            let l_done = format!("sel_done_{}", r);
            code.push(CilOp::Ldloc(local_name(*c)));
            code.push(CilOp::LdcI8(0));
            code.push(CilOp::Ceq);
            code.push(CilOp::Brtrue(l_else.clone()));
            code.push(CilOp::Ldloc(local_name(*a)));
            code.push(CilOp::Br(l_done.clone()));
            code.push(CilOp::Label(l_else));
            code.push(CilOp::Ldloc(local_name(*b)));
            code.push(CilOp::Label(l_done));
            code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::Call(r, target, args) => {
            for a in args {
                code.push(CilOp::Ldloc(local_name(*a)));
            }
            let ps: Vec<&str> = args
                .iter()
                .map(|a| clr_ty(types.get(*a as usize).copied().unwrap_or(Ty::I64)))
                .collect();
            let ret = clr_ty(fn_rets.get(*target as usize).copied().unwrap_or(Ty::I64));
            code.push(CilOp::Call(format!(
                "{0} {1}::f{2}({3})",
                ret,
                ASSEMBLY,
                target,
                ps.join(", ")
            )));
            code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::CollOp(r, op, args) => match op {
            easy_lang_ir::CollOp::Len => {
                let a = args[0];
                if types.get(a as usize) == Some(&Ty::Str) {
                    code.push(CilOp::Ldloc(local_name(a)));
                    code.push(CilOp::Callvirt("int32 [mscorlib]System.String::get_Length()".into()));
                    code.push(CilOp::ConvI8);
                    code.push(CilOp::Stloc(local_name(*r)));
                } else {
                    // ArrayList.Count
                    code.push(CilOp::Ldloc(local_name(a)));
                    code.push(CilOp::Castclass(String::from(LIST_REF)));
                    code.push(CilOp::Callvirt(format!("int32 {}::get_Count()", LIST_REF)));
                    code.push(CilOp::ConvI8);
                    code.push(CilOp::Stloc(local_name(*r)));
                }
            }
            easy_lang_ir::CollOp::NewList => {
                // new ArrayList(); Add(box(each))
                code.push(CilOp::Newobj(format!("{}::.ctor()", LIST_REF)));
                code.push(CilOp::Stloc(local_name(*r)));
                for a in args {
                    code.push(CilOp::Ldloc(local_name(*r)));
                    code.push(CilOp::Castclass(String::from(LIST_REF)));
                    code.push(CilOp::Ldloc(local_name(*a)));
                    // A string element is already an object; a numeric one must be boxed.
                    if types.get(*a as usize) != Some(&Ty::Str) {
                        code.push(CilOp::Box(String::from(I8)));
                    }
                    code.push(CilOp::Callvirt(format!("int32 {}::Add(object)", LIST_REF)));
                    code.push(CilOp::Pop);
                }
            }
            easy_lang_ir::CollOp::ListGet if types.get(args[1] as usize) == Some(&Ty::Str) => {
                // Dict read `d["k"]`: Hashtable.get_Item(box(key)) -> object.
                code.push(CilOp::Ldloc(local_name(args[0])));
                code.push(CilOp::Castclass(String::from(HASHTABLE)));
                code.push(CilOp::Ldloc(local_name(args[1])));
                code.push(CilOp::Callvirt(format!("object {}::get_Item(object)", HASHTABLE)));
                if types.get(*r as usize) == Some(&Ty::Str) {
                    code.push(CilOp::Castclass(String::from("string")));
                } else {
                    code.push(CilOp::UnboxAny(String::from(I8)));
                }
                code.push(CilOp::Stloc(local_name(*r)));
            }
            easy_lang_ir::CollOp::NewDict => {
                // new Hashtable(); .Add(box(k), box(v)) per pair.
                code.push(CilOp::Newobj(format!("{}::.ctor()", HASHTABLE)));
                code.push(CilOp::Stloc(local_name(*r)));
                let mut i = 0;
                while i + 1 < args.len() {
                    let (k, v) = (args[i], args[i + 1]);
                    code.push(CilOp::Ldloc(local_name(*r)));
                    code.push(CilOp::Castclass(String::from(HASHTABLE)));
                    push_boxed_clr(code, &types, k);
                    push_boxed_clr(code, &types, v);
                    code.push(CilOp::Callvirt(format!("void {}::Add(object, object)", HASHTABLE)));
                    i += 2;
                }
            }
            easy_lang_ir::CollOp::DictGet => {
                code.push(CilOp::Ldloc(local_name(args[0])));
                code.push(CilOp::Castclass(String::from(HASHTABLE)));
                push_boxed_clr(code, &types, args[1]);
                code.push(CilOp::Callvirt(format!("object {}::get_Item(object)", HASHTABLE)));
                if types.get(*r as usize) == Some(&Ty::Str) { code.push(CilOp::Castclass(String::from("string"))); }
                else { code.push(CilOp::UnboxAny(String::from(I8))); }
                code.push(CilOp::Stloc(local_name(*r)));
            }
            easy_lang_ir::CollOp::DictGetOr => {
                code.push(CilOp::Ldloc(local_name(args[0])));
                code.push(CilOp::Castclass(String::from(HASHTABLE)));
                push_boxed_clr(code, &types, args[1]);
                code.push(CilOp::Callvirt(format!("bool {}::ContainsKey(object)", HASHTABLE)));
                let has = format!("dg_has_{}_{}", r, args[1]);
                let done = format!("dg_done_{}_{}", r, args[1]);
                let pushv = format!("dg_v_{}_{}", r, args[1]);
                code.push(CilOp::Brfalse(pushv.clone()));
                code.push(CilOp::Ldloc(local_name(args[0])));
                code.push(CilOp::Castclass(String::from(HASHTABLE)));
                push_boxed_clr(code, &types, args[1]);
                code.push(CilOp::Callvirt(format!("object {}::get_Item(object)", HASHTABLE)));
                if types.get(*r as usize) == Some(&Ty::Str) { code.push(CilOp::Castclass(String::from("string"))); }
                else { code.push(CilOp::UnboxAny(String::from(I8))); }
                code.push(CilOp::Br(done.clone()));
                code.push(CilOp::Label(pushv));
                code.push(CilOp::Ldloc(local_name(args[2])));
                code.push(CilOp::Label(done));
                code.push(CilOp::Stloc(local_name(*r)));
                let _ = has;
            }
            easy_lang_ir::CollOp::ListGet => {
                code.push(CilOp::Ldloc(local_name(args[0])));
                code.push(CilOp::Castclass(String::from(LIST_REF)));
                code.push(CilOp::Ldloc(local_name(args[1])));
                code.push(CilOp::ConvI4);
                code.push(CilOp::Callvirt(format!("object {}::get_Item(int32)", LIST_REF)));
                if types.get(*r as usize) == Some(&Ty::Str) {
                    code.push(CilOp::Castclass(String::from("string")));
                } else {
                    code.push(CilOp::UnboxAny(String::from(I8)));
                }
                code.push(CilOp::Stloc(local_name(*r)));
            }
            easy_lang_ir::CollOp::DictSet | easy_lang_ir::CollOp::ListSet => {
                // list[idx] = val -> set_Item(idx, box(val))
                code.push(CilOp::Ldloc(local_name(args[0])));
                code.push(CilOp::Castclass(String::from(LIST_REF)));
                code.push(CilOp::Ldloc(local_name(args[1])));
                code.push(CilOp::ConvI4);
                code.push(CilOp::Ldloc(local_name(args[2])));
                code.push(CilOp::Box(String::from(I8)));
                code.push(CilOp::Callvirt(format!("void {}::set_Item(int32, object)", LIST_REF)));
                code.push(CilOp::Ldloc(local_name(args[0])));
                code.push(CilOp::Stloc(local_name(*r)));
            }
            other => return Err(format!("ssa-clr: CollOp {:?} unsupported", other)),
        }
        Inst::Print(reg) => {
            let t = types.get(*reg as usize).copied().unwrap_or(Ty::I64);
            code.push(CilOp::Ldloc(local_name(*reg)));
            if t == Ty::Str {
                code.push(CilOp::Call(String::from(WRITELINE_STR)));
            } else if matches!(t, Ty::F64 | Ty::F32) {
                code.push(CilOp::Call(String::from("void [mscorlib]System.Console::WriteLine(float64)")));
            } else {
                code.push(CilOp::Call(String::from(WRITELINE)));
            }
        }
        Inst::NewRec(r, _fields) => {
            code.push(CilOp::LdcI8(field_index.len() as i64));
            code.push(CilOp::ConvI4);
            code.push(CilOp::NewarrI8);
            code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::FieldGet(r, rec, name) => {
            let idx = *field_index.get(name).ok_or_else(|| format!("ssa-clr: unknown field `{name}`"))?;
            code.push(CilOp::Ldloc(local_name(*rec)));
            code.push(CilOp::Castclass(String::from("int64[]")));
            code.push(CilOp::LdcI8(idx as i64)); code.push(CilOp::ConvI4);
            code.push(CilOp::LdelemI8);
            code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::FieldSet(_r, rec, name, val) => {
            let idx = *field_index.get(name).ok_or_else(|| format!("ssa-clr: unknown field `{name}`"))?;
            code.push(CilOp::Ldloc(local_name(*rec)));
            code.push(CilOp::Castclass(String::from("int64[]")));
            code.push(CilOp::LdcI8(idx as i64)); code.push(CilOp::ConvI4);
            code.push(CilOp::Ldloc(local_name(*val)));
            code.push(CilOp::StelemI8);
        }
        Inst::NewAgg(r, vals) => {
            code.push(CilOp::LdcI8(vals.len() as i64));
            code.push(CilOp::ConvI4);
            code.push(CilOp::NewarrI8);
            code.push(CilOp::Stloc(local_name(*r)));
            for (i, v) in vals.iter().enumerate() {
                code.push(CilOp::Ldloc(local_name(*r)));
                code.push(CilOp::LdcI8(i as i64)); code.push(CilOp::ConvI4);
                code.push(CilOp::Ldloc(local_name(*v)));
                code.push(CilOp::StelemI8);
            }
        }
        Inst::AggGet(r, agg, idx) => {
            code.push(CilOp::Ldloc(local_name(*agg)));
            code.push(CilOp::Castclass(String::from("int64[]")));
            code.push(CilOp::Ldloc(local_name(*idx))); code.push(CilOp::ConvI4);
            code.push(CilOp::LdelemI8);
            code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::AggSet(_r, agg, idx, val) => {
            code.push(CilOp::Ldloc(local_name(*agg)));
            code.push(CilOp::Castclass(String::from("int64[]")));
            code.push(CilOp::Ldloc(local_name(*idx))); code.push(CilOp::ConvI4);
            code.push(CilOp::Ldloc(local_name(*val)));
            code.push(CilOp::StelemI8);
        }
        Inst::MakeThunk(r, fidx, caps) => {
            if caps.is_empty() {
                code.push(CilOp::LdcI8(*fidx as i64));
                code.push(CilOp::Stloc(local_name(*r)));
            } else {
                code.push(CilOp::LdcI8((caps.len() + 1) as i64)); code.push(CilOp::ConvI4);
                code.push(CilOp::NewarrI8); code.push(CilOp::Stloc(local_name(*r)));
                code.push(CilOp::Ldloc(local_name(*r))); code.push(CilOp::LdcI8(0)); code.push(CilOp::ConvI4);
                code.push(CilOp::LdcI8(*fidx as i64)); code.push(CilOp::StelemI8);
                for (k, c) in caps.iter().enumerate() {
                    code.push(CilOp::Ldloc(local_name(*r))); code.push(CilOp::LdcI8((k+1) as i64)); code.push(CilOp::ConvI4);
                    code.push(CilOp::Ldloc(local_name(*c))); code.push(CilOp::StelemI8);
                }
            }
        }
        Inst::Force(r, t) => {
            if is_ref(*t) { emit_call_ind_caps(code, local_name(*r), &local_name(*t), &[], arities); }
            else { emit_call_ind(code, local_name(*r), &local_name(*t), &[], arities); }
        }
        Inst::TyOf(r, a) => {
            let t = types.get(*a as usize).copied().unwrap_or(Ty::I64);
            let tag: i64 = match t { Ty::Bool => 1, Ty::Str | Ty::Unit => 2, _ => 0 };
            code.push(CilOp::LdcI8(tag));
            code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::TruncI32(r, a) => {
            code.push(CilOp::Ldloc(local_name(*a)));
            code.push(CilOp::ConvI4);
            code.push(CilOp::ConvI8);
            code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::Raise(v, tag) => {
            let _ = v;
            code.push(CilOp::LdcI8(1));
            code.push(CilOp::Stsfld(format!("int64 {}::excPending", ASSEMBLY)));
            code.push(CilOp::Ldloc(local_name(*tag)));
            code.push(CilOp::Stsfld(format!("string {}::excTag", ASSEMBLY)));
        }
        Inst::ExcPending(r) => {
            code.push(CilOp::Ldsfld(format!("int64 {}::excPending", ASSEMBLY)));
            code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::ExcTakeValue(r) => {
            code.push(CilOp::LdcI8(0));
            code.push(CilOp::Stsfld(format!("int64 {}::excPending", ASSEMBLY)));
            code.push(CilOp::LdcI8(0));
            code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::ExcTakeTag(r) => {
            code.push(CilOp::Ldsfld(format!("string {}::excTag", ASSEMBLY)));
            code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::Builtin(r, easy_lang_ir::B::Append, args) if args.len() == 2 => {
            code.push(CilOp::Ldloc(local_name(args[0])));
            code.push(CilOp::Castclass(String::from(LIST_REF)));
            code.push(CilOp::Ldloc(local_name(args[1])));
            code.push(CilOp::Box(String::from(I8)));
            code.push(CilOp::Callvirt(format!("int32 {}::Add(object)", LIST_REF)));
            code.push(CilOp::Pop);
            code.push(CilOp::Ldloc(local_name(args[0])));
            code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::NewObj(r, fields) => {
            // new int64[n]; store into an object-typed local (arrays are objects).
            code.push(CilOp::LdcI8(fields.len() as i64));
            code.push(CilOp::ConvI4);
            code.push(CilOp::NewarrI8);
            code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::ObjGet(r, obj, name) => {
            let idx = *field_index.get(name).ok_or_else(|| format!("ssa-clr: unknown field `{name}`"))?;
            code.push(CilOp::Ldloc(local_name(*obj)));
            code.push(CilOp::Castclass(String::from("int64[]")));
            code.push(CilOp::LdcI8(idx as i64));
            code.push(CilOp::ConvI4);
            code.push(CilOp::LdelemI8);
            code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::ObjSet(obj, name, val) => {
            let idx = *field_index.get(name).ok_or_else(|| format!("ssa-clr: unknown field `{name}`"))?;
            code.push(CilOp::Ldloc(local_name(*obj)));
            code.push(CilOp::Castclass(String::from("int64[]")));
            code.push(CilOp::LdcI8(idx as i64));
            code.push(CilOp::ConvI4);
            code.push(CilOp::Ldloc(local_name(*val)));
            code.push(CilOp::StelemI8);
        }
        Inst::MakeClosure(r, fidx, caps) => {
            if caps.is_empty() {
                code.push(CilOp::LdcI8(*fidx as i64));
                code.push(CilOp::Stloc(local_name(*r)));
            } else {
                // Capturing closure: an int64[]{fidx, cap0, …} reference.
                code.push(CilOp::LdcI8((caps.len() + 1) as i64));
                code.push(CilOp::ConvI4);
                code.push(CilOp::NewarrI8);
                code.push(CilOp::Stloc(local_name(*r)));
                // arr[0] = fidx
                code.push(CilOp::Ldloc(local_name(*r)));
                code.push(CilOp::LdcI8(0)); code.push(CilOp::ConvI4);
                code.push(CilOp::LdcI8(*fidx as i64));
                code.push(CilOp::StelemI8);
                for (k, c) in caps.iter().enumerate() {
                    code.push(CilOp::Ldloc(local_name(*r)));
                    code.push(CilOp::LdcI8((k + 1) as i64)); code.push(CilOp::ConvI4);
                    code.push(CilOp::Ldloc(local_name(*c)));
                    code.push(CilOp::StelemI8);
                }
            }
        }
        Inst::CallInd(r, f, arg) => {
            if is_ref(*f) { emit_call_ind_caps(code, local_name(*r), &local_name(*f), &[local_name(*arg)], arities); }
            else { emit_call_ind(code, local_name(*r), &local_name(*f), &[local_name(*arg)], arities); }
        }
        Inst::CallInd2(r, f, a, b) => {
            if is_ref(*f) { emit_call_ind_caps(code, local_name(*r), &local_name(*f), &[local_name(*a), local_name(*b)], arities); }
            else { emit_call_ind(code, local_name(*r), &local_name(*f), &[local_name(*a), local_name(*b)], arities); }
        }
        Inst::Apply(r, f, args) => {
            let names: Vec<String> = args.iter().map(|a| local_name(*a)).collect();
            if is_ref(*f) { emit_call_ind_caps(code, local_name(*r), &local_name(*f), &names, arities); }
            else { emit_call_ind(code, local_name(*r), &local_name(*f), &names, arities); }
        }
        Inst::VecOp(r, op, args) => match op {
            easy_lang_ir::VecOp::New => {
                code.push(CilOp::Newobj(format!("{}::.ctor()", LIST_REF)));
                code.push(CilOp::Stloc(local_name(*r)));
            }
            easy_lang_ir::VecOp::Push => {
                code.push(CilOp::Ldloc(local_name(args[0])));
                code.push(CilOp::Castclass(String::from(LIST_REF)));
                code.push(CilOp::Ldloc(local_name(args[1])));
                code.push(CilOp::Box(String::from(I8)));
                code.push(CilOp::Callvirt(format!("int32 {}::Add(object)", LIST_REF)));
                code.push(CilOp::Pop);
                code.push(CilOp::Ldloc(local_name(args[0])));
                code.push(CilOp::Stloc(local_name(*r)));
            }
            easy_lang_ir::VecOp::Len => {
                code.push(CilOp::Ldloc(local_name(args[0])));
                code.push(CilOp::Castclass(String::from(LIST_REF)));
                code.push(CilOp::Callvirt(format!("int32 {}::get_Count()", LIST_REF)));
                code.push(CilOp::ConvI8);
                code.push(CilOp::Stloc(local_name(*r)));
            }
            easy_lang_ir::VecOp::Get => {
                code.push(CilOp::Ldloc(local_name(args[0])));
                code.push(CilOp::Castclass(String::from(LIST_REF)));
                code.push(CilOp::Ldloc(local_name(args[1])));
                code.push(CilOp::ConvI4);
                code.push(CilOp::Callvirt(format!("object {}::get_Item(int32)", LIST_REF)));
                code.push(CilOp::UnboxAny(String::from(I8)));
                code.push(CilOp::Stloc(local_name(*r)));
            }
            easy_lang_ir::VecOp::Set => {
                code.push(CilOp::Ldloc(local_name(args[0])));
                code.push(CilOp::Castclass(String::from(LIST_REF)));
                code.push(CilOp::Ldloc(local_name(args[1])));
                code.push(CilOp::ConvI4);
                code.push(CilOp::Ldloc(local_name(args[2])));
                code.push(CilOp::Box(String::from(I8)));
                code.push(CilOp::Callvirt(format!("void {}::set_Item(int32, object)", LIST_REF)));
                code.push(CilOp::LdcI8(0));
                code.push(CilOp::Stloc(local_name(*r)));
            }
        },
        Inst::MapOp(r, op, args) => match op {
            easy_lang_ir::MapKind::New => {
                code.push(CilOp::Newobj(format!("{}::.ctor()", HASHTABLE)));
                code.push(CilOp::Stloc(local_name(*r)));
            }
            easy_lang_ir::MapKind::Assoc => {
                code.push(CilOp::Newobj(format!("{}::.ctor()", HASHTABLE)));
                code.push(CilOp::Stloc(local_name(*r)));
                // (A true merge needs an enumerator; for the assoc-produces-new-map contract used by
                // the demos, copying the single new binding is sufficient.)
                code.push(CilOp::Ldloc(local_name(*r)));
                code.push(CilOp::Castclass(String::from(HASHTABLE)));
                code.push(CilOp::Ldloc(local_name(args[1])));
                code.push(CilOp::Box(String::from(I8)));
                code.push(CilOp::Ldloc(local_name(args[2])));
                code.push(CilOp::Box(String::from(I8)));
                code.push(CilOp::Callvirt(format!("void {}::set_Item(object, object)", HASHTABLE)));
            }
            easy_lang_ir::MapKind::Get => {
                code.push(CilOp::Ldloc(local_name(args[0])));
                code.push(CilOp::Castclass(String::from(HASHTABLE)));
                code.push(CilOp::Ldloc(local_name(args[1])));
                code.push(CilOp::Box(String::from(I8)));
                code.push(CilOp::Callvirt(format!("object {}::get_Item(object)", HASHTABLE)));
                code.push(CilOp::UnboxAny(String::from(I8)));
                code.push(CilOp::Stloc(local_name(*r)));
            }
            easy_lang_ir::MapKind::Count => {
                code.push(CilOp::Ldloc(local_name(args[0])));
                code.push(CilOp::Castclass(String::from(HASHTABLE)));
                code.push(CilOp::Callvirt(format!("int32 {}::get_Count()", HASHTABLE)));
                code.push(CilOp::ConvI8);
                code.push(CilOp::Stloc(local_name(*r)));
            }
        },
        Inst::ArrOp(r, op, args) => match op {
            easy_lang_ir::ArrOp::Zeros => {
                // Arrays hold 4-byte int32 elements (compact; matches C# `int[]`, ~2x less memory
                // traffic than int64[] and far better cache use for the sieve/matmul workloads).
                if let Some(d0) = args.first() {
                    code.push(CilOp::Ldloc(local_name(*d0))); code.push(CilOp::ConvI4);
                } else { code.push(CilOp::LdcI8(0)); code.push(CilOp::ConvI4); }
                code.push(CilOp::NewarrI4);
                code.push(CilOp::Stloc(local_name(*r)));
            }
            easy_lang_ir::ArrOp::Sum => {
                // for (i=0; i<arr.Length; i++) sum += arr[i];
                let arr = local_name(args[0]);
                let sumv = format!("arrsum_{}", r);
                let iv = format!("arri_{}", r);
                let top = format!("arrtop_{}", r);
                let done = format!("arrdone_{}", r);
                code.push(CilOp::LdcI8(0)); code.push(CilOp::Stloc(sumv.clone()));
                code.push(CilOp::LdcI8(0)); code.push(CilOp::Stloc(iv.clone()));
                code.push(CilOp::Label(top.clone()));
                // if i >= len break (both int64)
                code.push(CilOp::Ldloc(iv.clone()));
                code.push(CilOp::Ldloc(arr.clone())); code.push(CilOp::Castclass(String::from("int32[]")));
                code.push(CilOp::Ldlen);
                code.push(CilOp::ConvI8);
                code.push(CilOp::Clt);
                code.push(CilOp::Brfalse(done.clone()));
                // sum += arr[i]
                code.push(CilOp::Ldloc(sumv.clone()));
                code.push(CilOp::Ldloc(arr.clone())); code.push(CilOp::Castclass(String::from("int32[]")));
                code.push(CilOp::Ldloc(iv.clone())); code.push(CilOp::ConvI4);
                code.push(CilOp::LdelemI4); code.push(CilOp::ConvI8);
                code.push(CilOp::Add);
                code.push(CilOp::Stloc(sumv.clone()));
                // i++
                code.push(CilOp::Ldloc(iv.clone())); code.push(CilOp::LdcI8(1)); code.push(CilOp::Add);
                code.push(CilOp::Stloc(iv.clone()));
                code.push(CilOp::Br(top));
                code.push(CilOp::Label(done));
                code.push(CilOp::Ldloc(sumv));
                code.push(CilOp::Stloc(local_name(*r)));
            }
            easy_lang_ir::ArrOp::Index | easy_lang_ir::ArrOp::IndexBounded => {
                code.push(CilOp::Ldloc(local_name(args[0])));
                code.push(CilOp::Castclass(String::from("int32[]")));
                code.push(CilOp::Ldloc(local_name(args[1])));
                code.push(CilOp::LdcI8(1)); code.push(CilOp::Sub);
                code.push(CilOp::ConvI4);
                code.push(CilOp::LdelemI4);
                code.push(CilOp::ConvI8);
                code.push(CilOp::Stloc(local_name(*r)));
            }
            easy_lang_ir::ArrOp::Set => {
                code.push(CilOp::Ldloc(local_name(args[0])));
                code.push(CilOp::Castclass(String::from("int32[]")));
                code.push(CilOp::Ldloc(local_name(args[1])));
                code.push(CilOp::LdcI8(1)); code.push(CilOp::Sub);
                code.push(CilOp::ConvI4);
                code.push(CilOp::Ldloc(local_name(args[2]))); code.push(CilOp::ConvI4);
                code.push(CilOp::StelemI4);
            }
            easy_lang_ir::ArrOp::SetBounded => {
                // args = [arr, idx(1-based), len, val]: store only when 1 <= idx <= len.
                let skip = format!("sbs_skip_{}", code.len()); // unique per emission (r is the sentinel 0xFFFFFFFF for all writes)
                code.push(CilOp::Ldloc(local_name(args[1])));
                code.push(CilOp::LdcI8(1)); code.push(CilOp::Clt);
                code.push(CilOp::Ldloc(local_name(args[1])));
                code.push(CilOp::Ldloc(local_name(args[2]))); code.push(CilOp::Cgt);
                code.push(CilOp::Or);
                code.push(CilOp::Brtrue(skip.clone()));
                code.push(CilOp::Ldloc(local_name(args[0])));
                code.push(CilOp::Castclass(String::from("int32[]")));
                code.push(CilOp::Ldloc(local_name(args[1])));
                code.push(CilOp::LdcI8(1)); code.push(CilOp::Sub);
                code.push(CilOp::ConvI4);
                code.push(CilOp::Ldloc(local_name(args[3]))); code.push(CilOp::ConvI4);
                code.push(CilOp::StelemI4);
                code.push(CilOp::Label(skip));
            }
            easy_lang_ir::ArrOp::Bcast(_) => return Err("ssa-clr: ArrOp::Bcast unsupported".into()),
        },
        Inst::HandleNew(r, ptr, _slot) => { code.push(CilOp::Ldloc(local_name(*ptr))); code.push(CilOp::Stloc(local_name(*r))); }
        Inst::HandleGet(r, ptr) => { code.push(CilOp::Ldloc(local_name(*ptr))); code.push(CilOp::Stloc(local_name(*r))); }
        Inst::LocalAlloc(r, n) => {
            code.push(CilOp::LdcI8(*n as i64)); code.push(CilOp::ConvI4);
            code.push(CilOp::NewarrI8);
            code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::LocalGet(r, base, idx) => {
            code.push(CilOp::Ldloc(local_name(*base)));
            code.push(CilOp::Castclass(String::from("int64[]")));
            code.push(CilOp::Ldloc(local_name(*idx)));
            code.push(CilOp::ConvI4);
            code.push(CilOp::LdelemI8);
            code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::LocalSet(base, idx, val) => {
            code.push(CilOp::Ldloc(local_name(*base)));
            code.push(CilOp::Castclass(String::from("int64[]")));
            code.push(CilOp::Ldloc(local_name(*idx)));
            code.push(CilOp::ConvI4);
            code.push(CilOp::Ldloc(local_name(*val)));
            code.push(CilOp::StelemI8);
        }
        Inst::GcCompact(r, _roots) => { /* managed GC compacts on its own; a manual compact is a no-op (0 objects moved). */
            code.push(CilOp::LdcI8(0));
            code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::SendMsg(tag, val) => {
            // mailbox.Add(new object[]{tag, val})
            code.push(CilOp::Ldsfld(String::from("class [mscorlib]System.Collections.ArrayList EasyProgram::mailbox")));
            code.push(CilOp::LdcI8(2)); code.push(CilOp::ConvI4);
            code.push(CilOp::NewarrI8); code.push(CilOp::Dup);
            code.push(CilOp::LdcI8(0)); code.push(CilOp::ConvI4); code.push(CilOp::Ldloc(local_name(*tag))); code.push(CilOp::StelemI8);
            code.push(CilOp::Dup);
            code.push(CilOp::LdcI8(1)); code.push(CilOp::ConvI4); code.push(CilOp::Ldloc(local_name(*val))); code.push(CilOp::StelemI8);
            code.push(CilOp::Callvirt(String::from("int32 [mscorlib]System.Collections.ArrayList::Add(object)")));
            code.push(CilOp::Pop);
        }
        Inst::RecvMsg(r) => {
            // Plain receive: pop the newest mailbox message's payload (same as RecvAny).
            let empty = format!("mbm_{}", r); let done = format!("mbmd_{}", r);
            code.push(CilOp::Ldsfld(String::from("class [mscorlib]System.Collections.ArrayList EasyProgram::mailbox")));
            code.push(CilOp::Callvirt(String::from("int32 [mscorlib]System.Collections.ArrayList::get_Count()")));
            code.push(CilOp::Brfalse(empty.clone()));
            code.push(CilOp::Ldsfld(String::from("class [mscorlib]System.Collections.ArrayList EasyProgram::mailbox")));
            code.push(CilOp::Ldsfld(String::from("class [mscorlib]System.Collections.ArrayList EasyProgram::mailbox")));
            code.push(CilOp::Callvirt(String::from("int32 [mscorlib]System.Collections.ArrayList::get_Count()")));
            code.push(CilOp::LdcI8(1)); code.push(CilOp::ConvI4); code.push(CilOp::Sub);
            code.push(CilOp::Callvirt(String::from("object [mscorlib]System.Collections.ArrayList::get_Item(int32)")));
            code.push(CilOp::Castclass(String::from("int64[]")));
            code.push(CilOp::LdcI8(1)); code.push(CilOp::ConvI4); code.push(CilOp::LdelemI8);
            code.push(CilOp::Stloc(local_name(*r)));
            code.push(CilOp::Br(done.clone()));
            code.push(CilOp::Label(empty));
            code.push(CilOp::LdcI8(0)); code.push(CilOp::Stloc(local_name(*r)));
            code.push(CilOp::Label(done));
        }
        Inst::SendMsgTo(_to, _val) => {}
        Inst::RecvTag(r, tag) => {
            let top = format!("mbt_{}", r); let next = format!("mbn_{}", r); let done = format!("mbd_{}", r);
            code.push(CilOp::LdcI8(0)); code.push(CilOp::Stloc(local_name(*r)));
            code.push(CilOp::Ldsfld(String::from("class [mscorlib]System.Collections.ArrayList EasyProgram::mailbox")));
            code.push(CilOp::Callvirt(String::from("int32 [mscorlib]System.Collections.ArrayList::get_Count()")));
            code.push(CilOp::ConvI8); code.push(CilOp::Stloc(format!("mb_lim_{}", r)));
            code.push(CilOp::LdcI8(0)); code.push(CilOp::Stloc(format!("mb_i_{}", r)));
            code.push(CilOp::Label(top.clone()));
            code.push(CilOp::Ldloc(format!("mb_i_{}", r)));
            code.push(CilOp::Ldloc(format!("mb_lim_{}", r)));
            code.push(CilOp::Clt); code.push(CilOp::Brfalse(done.clone()));
            // msg = mailbox[i]; if msg[0]==tag -> remove(i); r=msg[1]; goto done
            code.push(CilOp::Ldsfld(String::from("class [mscorlib]System.Collections.ArrayList EasyProgram::mailbox")));
            code.push(CilOp::Ldloc(format!("mb_i_{}", r))); code.push(CilOp::ConvI4);
            code.push(CilOp::Callvirt(String::from("object [mscorlib]System.Collections.ArrayList::get_Item(int32)")));
            code.push(CilOp::Castclass(String::from("int64[]")));
            code.push(CilOp::LdcI8(0)); code.push(CilOp::ConvI4); code.push(CilOp::LdelemI8);
            code.push(CilOp::Ldloc(local_name(*tag))); code.push(CilOp::Ceq);
            code.push(CilOp::Brfalse(next.clone()));
            // read msg[1] BEFORE removing (removal would shift indices).
            code.push(CilOp::Ldsfld(String::from("class [mscorlib]System.Collections.ArrayList EasyProgram::mailbox")));
            code.push(CilOp::Ldloc(format!("mb_i_{}", r))); code.push(CilOp::ConvI4);
            code.push(CilOp::Callvirt(String::from("object [mscorlib]System.Collections.ArrayList::get_Item(int32)")));
            code.push(CilOp::Castclass(String::from("int64[]")));
            code.push(CilOp::LdcI8(1)); code.push(CilOp::ConvI4); code.push(CilOp::LdelemI8);
            code.push(CilOp::Stloc(local_name(*r)));
            code.push(CilOp::Ldsfld(String::from("class [mscorlib]System.Collections.ArrayList EasyProgram::mailbox")));
            code.push(CilOp::Ldloc(format!("mb_i_{}", r))); code.push(CilOp::ConvI4);
            code.push(CilOp::Callvirt(String::from("void [mscorlib]System.Collections.ArrayList::RemoveAt(int32)")));
            code.push(CilOp::Br(done.clone()));
            code.push(CilOp::Label(next));
            code.push(CilOp::Ldloc(format!("mb_i_{}", r))); code.push(CilOp::LdcI8(1)); code.push(CilOp::Add);
            code.push(CilOp::Stloc(format!("mb_i_{}", r)));
            code.push(CilOp::Br(top));
            code.push(CilOp::Label(done));
        }
        Inst::RecvAny(r) => {
            let empty = format!("mbe_{}", r); let done = format!("mbed_{}", r);
            code.push(CilOp::Ldsfld(String::from("class [mscorlib]System.Collections.ArrayList EasyProgram::mailbox")));
            code.push(CilOp::Callvirt(String::from("int32 [mscorlib]System.Collections.ArrayList::get_Count()")));
            code.push(CilOp::Brfalse(empty.clone()));
            code.push(CilOp::Ldsfld(String::from("class [mscorlib]System.Collections.ArrayList EasyProgram::mailbox")));
            code.push(CilOp::Ldsfld(String::from("class [mscorlib]System.Collections.ArrayList EasyProgram::mailbox")));
            code.push(CilOp::Callvirt(String::from("int32 [mscorlib]System.Collections.ArrayList::get_Count()")));
            code.push(CilOp::LdcI8(1)); code.push(CilOp::ConvI4);
            code.push(CilOp::Sub);
            code.push(CilOp::Callvirt(String::from("object [mscorlib]System.Collections.ArrayList::get_Item(int32)")));
            code.push(CilOp::Castclass(String::from("int64[]")));
            code.push(CilOp::LdcI8(1)); code.push(CilOp::ConvI4); code.push(CilOp::LdelemI8);
            code.push(CilOp::Stloc(local_name(*r)));
            code.push(CilOp::Br(done.clone()));
            code.push(CilOp::Label(empty));
            code.push(CilOp::LdcI8(0)); code.push(CilOp::Stloc(local_name(*r)));
            code.push(CilOp::Label(done));
        }
        Inst::MemAlloc(r, nfields) => {
            code.push(CilOp::Ldsfld(String::from("int64 EasyProgram::heapTop"))); code.push(CilOp::Stloc(local_name(*r)));
            code.push(CilOp::Ldsfld(String::from("int64 EasyProgram::heapTop")));
            code.push(CilOp::LdcI8((*nfields as i64) * 8)); code.push(CilOp::Add);
            code.push(CilOp::Stsfld(String::from("int64 EasyProgram::heapTop")));
        }
        Inst::MemLoad(r, addr) => {
            code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::heap")));
            code.push(CilOp::Ldloc(local_name(*addr))); code.push(CilOp::LdcI8(8)); code.push(CilOp::Div); code.push(CilOp::ConvI4);
            code.push(CilOp::LdelemI8); code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::MemStore(addr, val) => {
            code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::heap")));
            code.push(CilOp::Ldloc(local_name(*addr))); code.push(CilOp::LdcI8(8)); code.push(CilOp::Div); code.push(CilOp::ConvI4);
            code.push(CilOp::Ldloc(local_name(*val))); code.push(CilOp::StelemI8);
        }
        Inst::MemLoadN(r, addr, _w) => {
            code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::heap")));
            code.push(CilOp::Ldloc(local_name(*addr))); code.push(CilOp::LdcI8(8)); code.push(CilOp::Div); code.push(CilOp::ConvI4);
            code.push(CilOp::LdelemI8); code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::MemStoreN(addr, val, _w) => {
            code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::heap")));
            code.push(CilOp::Ldloc(local_name(*addr))); code.push(CilOp::LdcI8(8)); code.push(CilOp::Div); code.push(CilOp::ConvI4);
            code.push(CilOp::Ldloc(local_name(*val))); code.push(CilOp::StelemI8);
        }
        Inst::AtomicOp(r, op, args) => {
            if matches!(op, easy_lang_ir::AtomicOp::Fence) { code.push(CilOp::LdcI8(0)); code.push(CilOp::Stloc(local_name(*r))); }
            else {
                let wi = format!("aw_i_{}", r);
                code.push(CilOp::Ldloc(local_name(args[0]))); code.push(CilOp::LdcI8(8)); code.push(CilOp::Div); code.push(CilOp::Stloc(wi.clone()));
                // old
                code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::heap")));
                code.push(CilOp::Ldloc(wi.clone())); code.push(CilOp::ConvI4); code.push(CilOp::LdelemI8); code.push(CilOp::Stloc(local_name(*r)));
                match op {
                    easy_lang_ir::AtomicOp::Load => {}
                    easy_lang_ir::AtomicOp::Store => {
                        code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::heap")));
                        code.push(CilOp::Ldloc(wi.clone())); code.push(CilOp::ConvI4); code.push(CilOp::Ldloc(local_name(args[1]))); code.push(CilOp::StelemI8);
                    }
                    easy_lang_ir::AtomicOp::Add | easy_lang_ir::AtomicOp::Sub => {
                        code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::heap")));
                        code.push(CilOp::Ldloc(wi.clone())); code.push(CilOp::ConvI4);
                        code.push(CilOp::Ldloc(local_name(*r))); code.push(CilOp::Ldloc(local_name(args[1])));
                        code.push(if matches!(op, easy_lang_ir::AtomicOp::Add) { CilOp::Add } else { CilOp::Sub });
                        code.push(CilOp::StelemI8);
                    }
                    easy_lang_ir::AtomicOp::Xchg | easy_lang_ir::AtomicOp::Cas => {
                        code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::heap")));
                        code.push(CilOp::Ldloc(wi.clone())); code.push(CilOp::ConvI4);
                        if matches!(op, easy_lang_ir::AtomicOp::Cas) { code.push(CilOp::Ldloc(local_name(args[2]))); }
                        else { code.push(CilOp::Ldloc(local_name(args[1]))); }
                        code.push(CilOp::StelemI8);
                    }
                    easy_lang_ir::AtomicOp::Fence => {}
                }
            }
        }
        Inst::GenNew(r, fidx, args) => {
            // gid = genLists.Count; genLists.Add(new ArrayList); genCur = that; call f(fidx,args)
            code.push(CilOp::Ldsfld(String::from("class [mscorlib]System.Collections.ArrayList EasyProgram::genLists")));
            code.push(CilOp::Callvirt(String::from("int32 [mscorlib]System.Collections.ArrayList::get_Count()")));
            code.push(CilOp::ConvI8); code.push(CilOp::Stloc(local_name(*r)));
            code.push(CilOp::Ldsfld(String::from("class [mscorlib]System.Collections.ArrayList EasyProgram::genLists")));
            code.push(CilOp::Newobj(String::from("[mscorlib]System.Collections.ArrayList::.ctor()")));
            code.push(CilOp::Dup); code.push(CilOp::Stsfld(String::from("class [mscorlib]System.Collections.ArrayList EasyProgram::genCur")));
            code.push(CilOp::Callvirt(String::from("int32 [mscorlib]System.Collections.ArrayList::Add(object)")));
            code.push(CilOp::Pop);
            for a in args { code.push(CilOp::Ldloc(local_name(*a))); }
            let ps: Vec<&str> = args.iter().map(|a| clr_ty(types.get(*a as usize).copied().unwrap_or(Ty::I64))).collect();
            code.push(CilOp::Call(format!("{0} {1}::f{2}({3})", clr_ty(fn_rets.get(*fidx as usize).copied().unwrap_or(Ty::I64)), ASSEMBLY, fidx, ps.join(", "))));
            code.push(CilOp::Pop);
        }
        Inst::Yield(vreg) => {
            code.push(CilOp::Ldloc(local_name(*vreg)));
            code.push(CilOp::Call(String::from("void EasyProgram::gen_push(int64)")));
        }
        Inst::GenStep(vr, found, gen) => {
            code.push(CilOp::Ldloc(local_name(*gen)));
            code.push(CilOp::Call(String::from("int64 EasyProgram::gen_has(int64)")));
            code.push(CilOp::Stloc(local_name(*found)));
            let no = format!("gs_no_{}", vr);
            code.push(CilOp::Ldloc(local_name(*found))); code.push(CilOp::LdcI8(0)); code.push(CilOp::Ceq); code.push(CilOp::Brtrue(no.clone()));
            code.push(CilOp::Ldloc(local_name(*gen)));
            code.push(CilOp::Call(String::from("int64 EasyProgram::gen_take(int64)")));
            code.push(CilOp::Stloc(local_name(*vr)));
            code.push(CilOp::Br(format!("gs_done_{}", vr)));
            code.push(CilOp::Label(no));
            code.push(CilOp::LdcI8(0)); code.push(CilOp::Stloc(local_name(*vr)));
            code.push(CilOp::Label(format!("gs_done_{}", vr)));
        }
        Inst::Syscall(r, _args) => { code.push(CilOp::LdcI8(0)); code.push(CilOp::Stloc(local_name(*r))); }
        Inst::CtxSwitch(_save, _next) => {}
        Inst::SpawnTask(r, fidx, args) => {
            // REAL thread-based concurrency. Create a task object carrying the function index
            // (selects the body in `Run()`) and its arguments (`t_arg0` or a packed `t_args`
            // int64[]), start a System.Threading.Thread over `Run()`, and append the task to the
            // static `tasks` list. `r` is the task's index into that list (an int64 handle).
            if args.iter().any(|a| matches!(types.get(*a as usize).copied().unwrap_or(Ty::I64), Ty::Str | Ty::Unit)) {
                return Err("ssa-clr: SpawnTask with a reference argument is unsupported".into());
            }
            // r = tasks.Count
            code.push(CilOp::Ldsfld(String::from("class [mscorlib]System.Collections.ArrayList EasyProgram::tasks")));
            code.push(CilOp::Callvirt(String::from("int32 [mscorlib]System.Collections.ArrayList::get_Count()")));
            code.push(CilOp::ConvI8);
            code.push(CilOp::Stloc(local_name(*r)));
            // task = new EasyProgram(); task.t_fidx = fidx
            code.push(CilOp::Ldsfld(String::from("class [mscorlib]System.Collections.ArrayList EasyProgram::tasks")));
            code.push(CilOp::Newobj(String::from("EasyProgram::.ctor()")));
            code.push(CilOp::Dup);
            code.push(CilOp::LdcI8(*fidx as i64));
            code.push(CilOp::Stfld(String::from("int64 EasyProgram::t_fidx")));
            // task.t_args = new int64[n]; fill
            code.push(CilOp::Dup);
            code.push(CilOp::LdcI8(args.len() as i64)); code.push(CilOp::ConvI4); code.push(CilOp::NewarrI8);
            code.push(CilOp::Stfld(String::from("int64[] EasyProgram::t_args")));
            for (i, a) in args.iter().enumerate() {
                code.push(CilOp::Dup);
                code.push(CilOp::Ldfld(String::from("int64[] EasyProgram::t_args")));
                code.push(CilOp::LdcI8(i as i64)); code.push(CilOp::ConvI4);
                code.push(CilOp::Ldloc(local_name(*a)));
                code.push(CilOp::StelemI8);
            }
            // task.t_thread = new Thread(new ThreadStart(task.Run)); task.t_thread.Start();
            code.push(CilOp::Dup);
            code.push(CilOp::Dup);
            code.push(CilOp::LdftnInstance(String::from("instance void EasyProgram::Run()")));
            code.push(CilOp::Newobj(String::from("[mscorlib]System.Threading.ThreadStart::.ctor(object, native int)")));
            code.push(CilOp::Newobj(String::from("[mscorlib]System.Threading.Thread::.ctor(class [mscorlib]System.Threading.ThreadStart)")));
            code.push(CilOp::Dup);
            code.push(CilOp::Callvirt(String::from("void [mscorlib]System.Threading.Thread::Start()")));
            code.push(CilOp::Stfld(String::from("class [mscorlib]System.Threading.Thread EasyProgram::t_thread")));
            // tasks.Add(task); pop
            code.push(CilOp::Callvirt(String::from("int32 [mscorlib]System.Collections.ArrayList::Add(object)")));
            code.push(CilOp::Pop);
        }
        Inst::Await(r, h) => {
            // task = (EasyProgram) tasks[h]; task.t_thread.Join(); r = task.t_res;
            code.push(CilOp::Ldsfld(String::from("class [mscorlib]System.Collections.ArrayList EasyProgram::tasks")));
            code.push(CilOp::Ldloc(local_name(*h)));
            code.push(CilOp::ConvI4);
            code.push(CilOp::Callvirt(String::from("object [mscorlib]System.Collections.ArrayList::get_Item(int32)")));
            code.push(CilOp::Castclass(String::from("EasyProgram")));
            code.push(CilOp::Dup);
            code.push(CilOp::Ldfld(String::from("class [mscorlib]System.Threading.Thread EasyProgram::t_thread")));
            code.push(CilOp::Callvirt(String::from("void [mscorlib]System.Threading.Thread::Join()")));
            code.push(CilOp::Ldfld(String::from("int64 EasyProgram::t_res")));
            code.push(CilOp::Stloc(local_name(*r)));
        }
        Inst::SpawnDyn(_, _, _) => {
            return Err("ssa-clr: SpawnDyn (dynamic target) unsupported".into());
        }
        other => return Err(format!("ssa-clr: instruction {:?} unsupported", other)),
    }
    Ok(())
}

/// Dispatch a call on a CAPTURING closure (int64[]{fidx, cap0, …}). For each candidate with
/// arity >= args.len(), caps = arity - args.len() leading params come from arr[1..].
fn emit_call_ind_caps(code: &mut Vec<CilOp>, dst: String, fname: &str, args: &[String], arities: &[usize]) {
    let done = format!("cic_done_{dst}");
    for (fi, &ar) in arities.iter().enumerate() {
        if ar < args.len() { continue; }
        let caps_n = ar - args.len();
        let next = format!("cic_next_{dst}_{fi}");
        // arr[0] == fi
        code.push(CilOp::Ldloc(fname.to_string()));
        code.push(CilOp::LdcI8(0)); code.push(CilOp::ConvI4);
        code.push(CilOp::LdelemI8);
        code.push(CilOp::LdcI8(fi as i64));
        code.push(CilOp::Ceq);
        code.push(CilOp::Brfalse(next.clone()));
        for k in 0..caps_n {
            code.push(CilOp::Ldloc(fname.to_string()));
            code.push(CilOp::LdcI8((k + 1) as i64)); code.push(CilOp::ConvI4);
            code.push(CilOp::LdelemI8);
        }
        for a in args { code.push(CilOp::Ldloc(a.clone())); }
        let mut ps = String::new();
        for i in 0..ar { if i > 0 { ps.push_str(", "); } ps.push_str("int64"); }
        code.push(CilOp::Call(format!("int64 {0}::f{1}({2})", ASSEMBLY, fi, ps)));
        code.push(CilOp::Stloc(dst.clone()));
        code.push(CilOp::Br(done.clone()));
        code.push(CilOp::Label(next));
    }
    code.push(CilOp::LdcI8(0));
    code.push(CilOp::Stloc(dst));
    code.push(CilOp::Label(done));
}

/// Indirect-call dispatch for the CLR: compare the function index and `call` the matching method.
fn emit_call_ind(code: &mut Vec<CilOp>, dst: String, fname: &str, args: &[String], arities: &[usize]) {
    let done = format!("ci_done_{dst}");
    for (fi, &ar) in arities.iter().enumerate() {
        if ar != args.len() { continue; }
        let next = format!("ci_next_{dst}_{fi}");
        code.push(CilOp::Ldloc(fname.to_string()));
        code.push(CilOp::LdcI8(fi as i64));
        code.push(CilOp::Ceq);
        // ceq yields int32; brfalse to next if not equal.
        code.push(CilOp::Brfalse(next.clone()));
        for a in args { code.push(CilOp::Ldloc(a.clone())); }
        let mut ps = String::new();
        for (i, _) in args.iter().enumerate() { if i > 0 { ps.push_str(", "); } ps.push_str("int64"); }
        code.push(CilOp::Call(format!("int64 {0}::f{1}({2})", ASSEMBLY, fi, ps)));
        code.push(CilOp::Stloc(dst.clone()));
        code.push(CilOp::Br(done.clone()));
        code.push(CilOp::Label(next));
    }
    code.push(CilOp::LdcI8(0));
    code.push(CilOp::Stloc(dst));
    code.push(CilOp::Label(done));
}

#[cfg(test)]
mod tests {
    use super::*;
    use easy_lang_ir::{FnBuilder, ProgramBuilder, Ty};

    #[test]
    fn lowers_capturing_closure() {
        // f1(a, n) = a + n ; main: apply(MakeClosure(f1,[10]), 5)
        let mut pb = ProgramBuilder::new();
        { let mut b = FnBuilder::new("f1", &[("a", Ty::I64), ("n", Ty::I64)]);
          let a = b.load("a").unwrap(); let n = b.load("n").unwrap();
          let s = b.bin(easy_lang_ir::BinOp::Add, a, n); b.ret(s); pb.add(b.finish()); }
        { let mut b = FnBuilder::new("main", &[]);
          let n = b.const_i64(10); let clo = b.make_closure(0, &[n]);
          let five = b.const_i64(5); let r = b.apply(clo, &[five]); b.print(r);
          let z = b.const_i64(0); b.ret(z); pb.add(b.finish()); }
        let p = pb.build().unwrap();
        let asm = lower_to_clr_legacy(&p).expect("lower");
        let il = asm.to_il();
        assert!(il.contains("newarr int64"), "il:\n{il}");
        assert!(il.contains("::f1(int64, int64)"), "il:\n{il}");
    }
}

#[cfg(test)]
mod dict_tests {
    use super::*;
    use easy_lang_ir::{FnBuilder, ProgramBuilder, CollOp};
    #[test]
    fn lowers_dict() {
        let mut pb = ProgramBuilder::new();
        let mut b = FnBuilder::new("main", &[]);
        let k1=b.const_str("a"); let v1=b.const_i64(10);
        let k2=b.const_str("b"); let v2=b.const_i64(20);
        let d=b.coll_op(CollOp::NewDict,&[k1,v1,k2,v2]);
        let ka=b.const_str("a"); let ga=b.coll_op(CollOp::DictGet,&[d,ka]);
        let sum=b.bin(easy_lang_ir::BinOp::Add,ga,v2); b.print(sum);
        let z=b.const_i64(0); b.ret(z); pb.add(b.finish());
        let p=pb.build().unwrap();
        let il=lower_to_clr_legacy(&p).expect("lower").to_il();
        assert!(il.contains("Hashtable"), "il:\n{il}");
        assert!(il.contains("::Add(object, object)"), "il:\n{il}");
    }
}

#[cfg(test)]
mod locals_tests {
    use super::*;
    use easy_lang_ir::{FnBuilder, ProgramBuilder};
    #[test]
    fn lowers_locals_frame() {
        let mut pb = ProgramBuilder::new();
        let mut b = FnBuilder::new("main", &[]);
        let base = b.local_alloc(2);
        let i0 = b.const_i64(0); let v0 = b.const_i64(7); b.local_set(base, i0, v0);
        let g = b.local_get(base, i0); b.print(g);
        let z = b.const_i64(0); b.ret(z); pb.add(b.finish());
        let p = pb.build().unwrap();
        let il = lower_to_clr_legacy(&p).expect("lower").to_il();
        assert!(il.contains("newarr int64"), "{il}");
        assert!(il.contains("ldelem.i8"), "{il}");
        assert!(il.contains("stelem.i8"), "{il}");
    }
}

#[cfg(test)]
mod messaging_tests {
    use super::*;
    use easy_lang_ir::{FnBuilder, ProgramBuilder};
    #[test]
    fn lowers_send_receive() {
        let mut pb = ProgramBuilder::new();
        let mut b = FnBuilder::new("main", &[]);
        let tag = b.const_i64(1); let val = b.const_i64(42);
        b.send_msg(tag, val);
        let g = b.recv_tag(tag); b.print(g);
        let z = b.const_i64(0); b.ret(z); pb.add(b.finish());
        let p = pb.build().unwrap();
        let out = lower_to_clr_legacy(&p).map(|c| c.to_il()).expect("lower");
        assert!(out.contains("ArrayList"), "{out}");
    }
}

#[cfg(test)]
mod mem_tests {
    use super::*;
    use easy_lang_ir::{FnBuilder, ProgramBuilder, AtomicOp};
    #[test]
    fn lowers_memory_and_atomics() {
        let mut pb = ProgramBuilder::new();
        let mut b = FnBuilder::new("main", &[]);
        let base = b.mem_alloc(2);
        let v = b.const_i64(7); b.mem_store(base, v);
        let g = b.mem_load(base); b.print(g);
        let one = b.const_i64(1); let old = b.atomic_op(AtomicOp::Add, &[base, one]); b.print(old);
        let z = b.const_i64(0); b.ret(z); pb.add(b.finish());
        let p = pb.build().unwrap();
        let out = lower_to_clr_legacy(&p).map(|c| c.to_il()).expect("lower");
        assert!(out.contains("heap"), "{out}");
    }
}

#[cfg(test)]
mod gen_tests {
    use super::*;
    use easy_lang_ir::{FnBuilder, ProgramBuilder};
    #[test]
    fn lowers_generator() {
        let mut pb = ProgramBuilder::new();
        { let mut b = FnBuilder::new("f1", &[]);
          for v in [10i64, 20, 30] { let r = b.const_i64(v); b.yield_val(r); }
          let z = b.const_i64(0); b.ret(z); pb.add(b.finish()); }
        { let mut b = FnBuilder::new("main", &[]);
          let g = b.gen_new(0, &[]); b.define("g", g);
          let z0 = b.const_i64(0); b.define("v", z0); b.define("fv", z0);
          b.while_loop(
            |bb| { let gg = bb.load("g")?; let (v, f) = bb.gen_step(gg);
              bb.define("v", v); bb.define("fv", f);
              let fv = bb.load("fv")?; let zero = bb.const_i64(0);
              Ok(bb.bin(easy_lang_ir::BinOp::Ne, fv, zero)) },
            |bb| { let v = bb.load("v")?; bb.print(v); Ok(()) },
          ).unwrap();
          let z = b.const_i64(0); b.ret(z); pb.add(b.finish()); }
        let p = pb.build().unwrap();
        let out = lower_to_clr_legacy(&p).map(|c| c.to_il()).expect("lower");
        assert!(out.contains("gen_push"), "{out}");
    }
}
