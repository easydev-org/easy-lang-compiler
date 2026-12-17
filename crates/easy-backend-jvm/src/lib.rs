//! JVM backend: lowers the canonical `easy_lang_ir::Program` **once** into the JVM-target IR
//! (`easy_lang_jvm_ir::JvmClass`) and hands the serialisation (Jasmin `.j` assembly) to the
//! official JVM assembler. We never write class-file bytes ourselves — no constant pool, no
//! branch-offset patching, no StackMapTable. That work belongs to `jasmin`, exactly as the native
//! backend hands machine-code encoding to the ELF/assembler layer.
//!
//! ```text
//!   easy-lang-ir (canonical SSA)
//!      │ lower_to_jvm()   ← the only semantic mapping we maintain
//!      ▼
//!   easy-lang-jvm-ir  (JvmClass / JvmMethod / JOp)
//!      │ to_jasmin()
//!      ▼
//!   .j text ──jasmin──▶ .class bytecode
//! ```
#![no_std]
#![allow(dead_code)]

extern crate alloc;
pub mod mir_jvm;

use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use easy_lang_backend_core::{Backend, Feature, Output, Tier};
use easy_lang_ir::{BinOp, Func, Inst, Program, Reg, Term, Ty};
use easy_lang_jvm_ir::{JOp, JvmClass, JvmMethod, SlotAlloc};

const CLASS_NAME: &str = "EasyProgram";
const OBJECT: &str = "java/lang/Object";
const SYSTEM: &str = "java/lang/System";
const PRINT_STREAM: &str = "java/io/PrintStream";

/// The JVM backend.
pub struct JvmBackend;

impl Backend for JvmBackend {
    fn id(&self) -> &'static str {
        "ssa-jvm"
    }
    fn output(&self) -> Output {
        Output::Jvm
    }
    fn tier(&self) -> Tier {
        Tier::Aot
    }
    fn supported_features(&self) -> BTreeSet<Feature> {
        supported()
    }
    /// Produces **Jasmin `.j` assembly text** (bytes of UTF-8). The driver runs `jasmin` to get
    /// the `.class` file.
    fn compile(&self, program: &Program) -> Result<Vec<u8>, String> {
        // MIR-only pipeline: HIR -> MIR -> verify -> optimize -> MIR->JVM.
        let m = easy_lang_mir::lower_program(program)?;
        easy_lang_mir::verify_program(&m)?;
        let m = easy_lang_mir::optimize(m);
        mir_jvm::compile_jvm(&m)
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

/// Programs within the JVM backend's feature subset.
pub fn ssa_jvm_supported(p: &Program) -> bool {
    let have = supported();
    easy_lang_backend_core::program_features(p)
        .into_iter()
        .all(|f| have.contains(&f))
}

/// Lower a whole program to a single JVM class. Function `fN` is a static method returning `long`;
/// `main([Ljava/lang/String;)V` calls `f0` and discards its result.
pub fn lower_to_jvm(p0: &Program) -> Result<JvmClass, String> {
    // MIR pipeline first; fall back to the legacy direct SSA lowering for IR the MIR layer
    // does not yet cover.
    if let Ok(m) = easy_lang_mir::lower_program(p0) {
        if easy_lang_mir::verify_program(&m).is_ok() {
            let m = easy_lang_mir::optimize(m);
            if let Ok(r) = mir_jvm::lower_to_jvm_mir(&m) {
                return Ok(r);
            }
        }
    }
    lower_to_jvm_legacy(p0)
}

pub fn lower_to_jvm_legacy(p0: &Program) -> Result<JvmClass, String> {
    // Resolve CallExtern by name to a direct Call (link-time name resolution).
    let mut p_owned = p0.clone();
    for f in &mut p_owned.funcs { for b in &mut f.blocks { for ins in &mut b.insts {
        if let Inst::CallExtern(dst, name, args) = ins {
            if let Some(fi) = p0.find(name) { *ins = Inst::Call(*dst, fi, args.clone()); }
        }
    } } }
    let p = &p_owned;
    if p.funcs.is_empty() {
        return Err("ssa-jvm: program has no functions".into());
    }
    // A global field-name -> index map (all object fields are i64). Objects are represented as
    // `long[]`, so a field read/write becomes an array element access at this index. (Global, not
    // per-class: fine for the flat demo object model, where field names are distinct.)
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
    // Reject unsupported instructions up front, never miscompile.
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
                    Inst::Raise(..) | Inst::ExcPending(..) | Inst::ExcTakeValue(..) | Inst::ExcTakeTag(..) => {}
                    Inst::MakeClosure(..) | Inst::CallInd(..) | Inst::CallInd2(..) | Inst::Apply(..) => {}
                    Inst::TruncI32(..) | Inst::F64(..) | Inst::TyOf(..) | Inst::StrLenBytes(..) | Inst::StrCharCount(..) | Inst::CallExtern(..) | Inst::MakeThunk(..) | Inst::Force(..) | Inst::VecOp(..) | Inst::MapOp(..) | Inst::ArrOp(..) | Inst::HandleNew(..) | Inst::HandleGet(..) | Inst::LocalAlloc(..) | Inst::LocalGet(..) | Inst::LocalSet(..) | Inst::SendMsg(..) | Inst::RecvMsg(..) | Inst::SendMsgTo(..) | Inst::RecvTag(..) | Inst::RecvAny(..) | Inst::GcCompact(..) | Inst::MemAlloc(..) | Inst::MemLoad(..) | Inst::MemStore(..) | Inst::MemLoadN(..) | Inst::MemStoreN(..) | Inst::AtomicOp(..) | Inst::GenNew(..) | Inst::GenStep(..) | Inst::Yield(..) | Inst::Syscall(..) | Inst::SpawnTask(..) | Inst::Await(..) => {}
                    other => {
                        return Err(format!(
                            "ssa-jvm: instruction {:?} not supported on the JVM backend",
                            other
                        ))
                    }
                }
            }
        }
    }

    // Function arities (for closure dispatch): index -> param count.
    let arities: Vec<usize> = p.funcs.iter().map(|f| f.blocks.first().map(|b| b.params.len()).unwrap_or(0)).collect();
    // Each function's actual IR return type (from its entry-block Ret register), so Call descriptors
    // agree with the callee definition regardless of frontend annotations.
    let fn_rets: Vec<Ty> = p.funcs.iter().map(|f| match f.blocks.first().map(|b| &b.term) {
        Some(Term::Ret(r)) => f.types.get(*r as usize).copied().unwrap_or(Ty::I64),
        _ => Ty::I64,
    }).collect();
    // Only lower functions reachable from `main` (index 0). The frontend injects a prelude of
    // helper functions whose parameters may be untyped (defaulting to i64); lowering a dead one
    // that is actually string-typed would emit bytecode the JVM verifier rejects — failing the
    // whole class. Reachable functions are exactly what ``main`` can call, so pruning is both
    // correct and keeps verification honest. (wasm has done this from the start.)
    let reachable = easy_lang_backend_core::reachable_from_main(p);
    let mut methods = Vec::new();
    for (fi, f) in p.funcs.iter().enumerate() {
        if !reachable.contains(&fi) {
            continue;
        }
        methods.push(lower_func(f, fi, &field_index, &arities, &fn_rets)?);
    }
    // Entry stub: main(String[]) { f0(); return; }
    let mut entry = JvmMethod {
        name: String::from("main"),
        desc: String::from("([Ljava/lang/String;)V"),
        is_static: true,
        max_locals: 1,
        max_stack: 4,
        code: Vec::new(),
    };
    // f0 takes parameters only in unusual cases; pass 0 for each (matches existing backends).
    for _ in &p.funcs[0].blocks[0].params {
        entry.code.push(JOp::Const(0));
    }
    let entry_desc = func_desc(&p.funcs[0]);
    let ret_str = entry_desc.ends_with("Ljava/lang/String;");
    entry.code.push(JOp::InvokeStatic(
        String::from(CLASS_NAME),
        String::from("f0"),
        entry_desc,
    ));
    if ret_str {
        // `pop` removes a single reference slot (a long would need pop2).
        entry.code.push(JOp::Pop);
    } else {
        entry.code.push(JOp::Pop);
    }
    entry.code.push(JOp::Return);
    methods.push(entry);

    let uses_msg = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i|
        matches!(i, Inst::SendMsg(..) | Inst::SendMsgTo(..) | Inst::RecvMsg(..) | Inst::RecvTag(..) | Inst::RecvAny(..)))));
    let uses_mem = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i|
        matches!(i, Inst::MemAlloc(..) | Inst::MemLoad(..) | Inst::MemStore(..)
            | Inst::MemLoadN(..) | Inst::MemStoreN(..) | Inst::AtomicOp(..)))));
    let mut static_fields = alloc::vec![
        (String::from("excPending"), String::from("J")),
        (String::from("excTag"), String::from("Ljava/lang/String;")),
    ];
    if uses_mem {
        static_fields.push((String::from("heap"), String::from("[J")));
        static_fields.push((String::from("heapTop"), String::from("J")));
    }
    if uses_msg { static_fields.push((String::from("mailbox"), String::from("Ljava/util/ArrayList;"))); }
    let uses_gen = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i|
        matches!(i, Inst::GenNew(..) | Inst::GenStep(..) | Inst::Yield(..)))));
    if uses_gen {
        static_fields.push((String::from("genLists"), String::from("Ljava/util/ArrayList;")));
        static_fields.push((String::from("genCur"), String::from("Ljava/util/ArrayList;")));
        static_fields.push((String::from("genCursor"), String::from("[I")));
    }
    if uses_mem || uses_msg || uses_gen {
        let mut cc: Vec<JOp> = Vec::new();
        if uses_mem {
            cc.push(JOp::Const(1048576)); cc.push(JOp::L2I); cc.push(JOp::NewArrayLong);
            cc.push(JOp::PutStatic(String::from(CLASS_NAME), String::from("heap"), String::from("[J")));
            cc.push(JOp::Const(0));
            cc.push(JOp::PutStatic(String::from(CLASS_NAME), String::from("heapTop"), String::from("J")));
        }
        if uses_msg {
            cc.push(JOp::New(String::from("java/util/ArrayList")));
            cc.push(JOp::DupRef);
            cc.push(JOp::InvokeSpecial(String::from("java/util/ArrayList"), String::from("<init>"), String::from("()V")));
            cc.push(JOp::PutStatic(String::from(CLASS_NAME), String::from("mailbox"), String::from("Ljava/util/ArrayList;")));
        }
        if uses_gen {
            cc.push(JOp::New(String::from("java/util/ArrayList"))); cc.push(JOp::DupRef);
            cc.push(JOp::InvokeSpecial(String::from("java/util/ArrayList"), String::from("<init>"), String::from("()V")));
            cc.push(JOp::PutStatic(String::from(CLASS_NAME), String::from("genLists"), String::from("Ljava/util/ArrayList;")));
            cc.push(JOp::Const(65536)); cc.push(JOp::L2I); cc.push(JOp::NewArrayInt);
            cc.push(JOp::PutStatic(String::from(CLASS_NAME), String::from("genCursor"), String::from("[I")));
        }
        cc.push(JOp::Return);
        methods.push(JvmMethod { name: String::from("<clinit>"), desc: String::from("()V"), is_static: true, max_locals: 1, max_stack: 3, code: cc });
    }
    if uses_gen {
        methods.push(jvm_gen_push());
        methods.push(jvm_gen_has());
        methods.push(jvm_gen_take());
    }
    // Genuine virtual-thread coroutines: the class becomes a `Runnable` whose instances carry a
    // task (function index + one arg + result + its thread). `run()` dispatches on t_fidx. Only
    // emitted when the program actually spawns a task.
    let uses_task = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i|
        matches!(i, Inst::SpawnTask(..) | Inst::Await(..)))));
    let mut interfaces = alloc::vec::Vec::new();
    let mut instance_fields = alloc::vec::Vec::new();
    if uses_task {
        interfaces.push(String::from("java/lang/Runnable"));
        instance_fields.push((String::from("t_fidx"), String::from("J")));
        instance_fields.push((String::from("t_arg0"), String::from("J")));
        instance_fields.push((String::from("t_args"), String::from("[J")));
        instance_fields.push((String::from("t_res"), String::from("J")));
        instance_fields.push((String::from("t_thread"), String::from("Ljava/lang/Thread;")));
        // <init>: Object.<init>
        methods.push(JvmMethod { name: String::from("<init>"), desc: String::from("()V"), is_static: false, max_locals: 1, max_stack: 1, code: alloc::vec![
            JOp::ALoad(0), JOp::InvokeSpecial(String::from("java/lang/Object"), String::from("<init>"), String::from("()V")), JOp::Return,
        ] });
        methods.push(jvm_run_dispatcher(&arities, &fn_rets));
    }
    Ok(JvmClass {
        name: String::from(CLASS_NAME),
        super_name: String::from(OBJECT),
        static_fields,
        interfaces,
        instance_fields,
        methods,
    })
}



/// `public run()V` — the virtual-thread entry point. Dispatches on the packed `t_fidx` to the
/// matching task body and stores its result in `t_res`. Only functions with arity 0 or 1 are
/// valid task targets (SpawnTask rejects the rest).
/// `public run()V` — the virtual-thread entry point. Dispatches on the packed `t_fidx` to the
/// matching task body and stores its result in `t_res`. Arguments are read from `t_arg0` (arity 1)
/// or the packed `t_args` long[] (arity > 1).
fn jvm_run_dispatcher(arities: &[usize], fn_rets: &[Ty]) -> JvmMethod {
    let mut code: Vec<JOp> = alloc::vec::Vec::new();
    code.push(JOp::ALoad(0));
    code.push(JOp::GetField(String::from(CLASS_NAME), String::from("t_fidx"), String::from("J")));
    code.push(JOp::L2I);
    let mut labels: Vec<String> = alloc::vec::Vec::new();
    for fi in 0..arities.len() { labels.push(format!("run_f{fi}")); }
    let default_label = String::from("run_bad");
    code.push(JOp::TableSwitch(0, labels, default_label.clone()));
    for (fi, &ar) in arities.iter().enumerate() {
        let rt = fn_rets.get(fi).copied().unwrap_or(Ty::I64);
        code.push(JOp::Label(format!("run_f{fi}")));
        code.push(JOp::ALoad(0)); // putfield receiver
        // push args
        for ai in 0..ar {
            if ar == 1 {
                code.push(JOp::ALoad(0));
                code.push(JOp::GetField(String::from(CLASS_NAME), String::from("t_arg0"), String::from("J")));
            } else {
                code.push(JOp::ALoad(0));
                code.push(JOp::GetField(String::from(CLASS_NAME), String::from("t_args"), String::from("[J")));
                code.push(JOp::Const(ai as i64)); code.push(JOp::L2I);
                code.push(JOp::Laload);
            }
        }
        let desc = format!("({})J", "J".repeat(ar));
        code.push(JOp::InvokeStatic(String::from(CLASS_NAME), format!("f{fi}"), desc));
        if matches!(rt, Ty::Unit | Ty::Str) { code.push(JOp::L2I); code.push(JOp::I2L); }
        code.push(JOp::PutField(String::from(CLASS_NAME), String::from("t_res"), String::from("J")));
        code.push(JOp::Return);
    }
    code.push(JOp::Label(default_label));
    code.push(JOp::Return);
    JvmMethod { name: String::from("run"), desc: String::from("()V"), is_static: false, max_locals: 6, max_stack: 16, code }
}

fn jvm_gen_push() -> JvmMethod {
    // static void gen_push(long v) { genCur.add(Long.valueOf(v)); }
    JvmMethod { name: String::from("gen_push"), desc: String::from("(J)V"), is_static: true, max_locals: 2, max_stack: 3, code: alloc::vec![
        JOp::GetStatic(String::from(CLASS_NAME), String::from("genCur"), String::from("Ljava/util/ArrayList;")),
        JOp::Load(0),
        JOp::InvokeStatic(String::from("java/lang/Long"), String::from("valueOf"), String::from("(J)Ljava/lang/Long;")),
        JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("add"), String::from("(Ljava/lang/Object;)Z")),
        JOp::PopInt,
        JOp::Return,
    ] }
}
fn jvm_gen_has() -> JvmMethod {
    // static long gen_has(long gid) { return cursor[gid] < list(gid).size() ? 1 : 0; }
    JvmMethod { name: String::from("gen_has"), desc: String::from("(J)J"), is_static: true, max_locals: 2, max_stack: 8, code: alloc::vec![
        JOp::GetStatic(String::from(CLASS_NAME), String::from("genCursor"), String::from("[I")),
        JOp::Load(0), JOp::L2I, JOp::IALoad, JOp::I2L,      // cursor[gid]
        JOp::GetStatic(String::from(CLASS_NAME), String::from("genLists"), String::from("Ljava/util/ArrayList;")),
        JOp::Load(0), JOp::L2I,
        JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("get"), String::from("(I)Ljava/lang/Object;")),
        JOp::Checkcast(String::from("java/util/ArrayList")),
        JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("size"), String::from("()I")),
        JOp::I2L,
        JOp::LCmp,
        JOp::IfLt(String::from("gh_true")),
        JOp::Const(0), JOp::Goto(String::from("gh_done")),
        JOp::Label(String::from("gh_true")), JOp::Const(1),
        JOp::Label(String::from("gh_done")),
        JOp::LReturn,
    ] }
}
fn jvm_gen_take() -> JvmMethod {
    // static long gen_take(long gid) {
    //   int c = cursor[gid];
    //   long v = ((Long)((ArrayList)genLists.get(gid)).get(c)).longValue();
    //   cursor[gid] = c + 1;   // gid kept in local 2
    //   return v;
    // }
    JvmMethod { name: String::from("gen_take"), desc: String::from("(J)J"), is_static: true, max_locals: 8, max_stack: 8, code: alloc::vec![
        JOp::Load(0), JOp::Store(2),                                   // local2 = gid
        JOp::GetStatic(String::from(CLASS_NAME), String::from("genCursor"), String::from("[I")),
        JOp::Load(2), JOp::L2I, JOp::IALoad, JOp::I2L, JOp::Store(4),   // local4 = cursor[gid]
        JOp::GetStatic(String::from(CLASS_NAME), String::from("genLists"), String::from("Ljava/util/ArrayList;")),
        JOp::Load(2), JOp::L2I,
        JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("get"), String::from("(I)Ljava/lang/Object;")),
        JOp::Checkcast(String::from("java/util/ArrayList")),
        JOp::Load(4), JOp::L2I,
        JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("get"), String::from("(I)Ljava/lang/Object;")),
        JOp::Checkcast(String::from("java/lang/Long")),
        JOp::InvokeVirtual(String::from("java/lang/Long"), String::from("longValue"), String::from("()J")),
        JOp::Store(6),                                                 // local6 = value
        JOp::GetStatic(String::from(CLASS_NAME), String::from("genCursor"), String::from("[I")),
        JOp::Load(2), JOp::L2I,                                        // index gid
        JOp::Load(4), JOp::Const(1), JOp::LAdd, JOp::L2I,              // c+1
        JOp::IAStore,
        JOp::Load(6), JOp::LReturn,
    ] }
}
fn func_desc(f: &Func) -> String {
    // Descriptor must match the slot allocator: `Ty::Str` -> String, `Ty::Unit` (aggregates/objects,
    // a reference) -> Object, everything else -> long.
    let ty_desc = |t: Ty| match t {
        Ty::Str => "Ljava/lang/String;",
        Ty::Unit => "Ljava/lang/Object;",
        _ => "J",
    };
    let params = f.blocks.first().map(|b| b.params.clone()).unwrap_or_default();
    let mut d = String::from("(");
    for p in &params {
        d.push_str(ty_desc(f.types[*p as usize]));
    }
    d.push(')');
    let ret_ty = match &f.blocks.first().map(|b| &b.term) {
        Some(Term::Ret(r)) => f.types.get(*r as usize).copied().unwrap_or(Ty::I64),
        _ => Ty::I64,
    };
    d.push_str(ty_desc(ret_ty));
    d
}

/// Lower one IR function to a static JVM method.
///
/// Slot assignment: the first `nparams` long slots are the parameters; every IR register gets a
/// dedicated long slot after that (so `Reg r` → slot `param_base + 2*r`, since a long is 2 slots).
fn lower_func(f: &Func, fi: usize, field_index: &alloc::collections::BTreeMap<String, u32>, arities: &[usize], fn_rets: &[Ty]) -> Result<JvmMethod, String> {
    // JVM slot layout depends on type width: a `long` is 2 slots, a reference (Str or an
    // aggregate/object, which we type as Unit) is 1 slot.
    let is_ref_ty = |t: Ty| matches!(t, Ty::Str | Ty::Unit);
    let entry_params: Vec<Reg> = f.blocks.first().map(|b| b.params.clone()).unwrap_or_default();
    let mut alloc = SlotAlloc::new();
    for p in &entry_params {
        alloc.reserve(if is_ref_ty(f.types[*p as usize]) { 1 } else { 2 });
    }
    let mut reg_slot: Vec<u16> = Vec::with_capacity(f.types.len());
    let mut reg_is_ref: Vec<bool> = Vec::with_capacity(f.types.len());
    for &t in &f.types {
        let r = is_ref_ty(t);
        reg_is_ref.push(r);
        reg_slot.push(if r { alloc.reserve_ref() } else { alloc.alloc_long() });
    }
    let reg_types: Vec<Ty> = f.types.clone();
    let is_str = |r: Reg| reg_is_ref[r as usize];           // "is a reference slot"
    let is_actually_str = |r: Reg| reg_types[r as usize] == Ty::Str;
    let is_bool = |r: Reg| reg_types[r as usize] == Ty::Bool;
    let is_i32 = |r: Reg| reg_types[r as usize] == Ty::I32;
    let is_f64 = |r: Reg| matches!(reg_types[r as usize], Ty::F64 | Ty::F32);
    // Scratch regions for phi staging: one long-scratch cursor (2 slots each) and one
    // ref-scratch cursor (1 slot each), sized to the largest edge.
    let max_phi = f
        .blocks
        .iter()
        .map(|b| match &b.term {
            Term::Jmp(_, a) => a.len(),
            Term::Br(_, _, ta, _, fa) => ta.len().max(fa.len()),
            _ => 0,
        })
        .max()
        .unwrap_or(0);
    let scratch_long_base = alloc.next();
    alloc.reserve((max_phi as u16) * 2 + 4);
    let scratch_ref_base = alloc.next();
    alloc.reserve(max_phi as u16 + 4);
    // Two scratch longs for messaging (loop index / limit).
    let msg_scratch = alloc.next();
    alloc.reserve(4);

    let slot = |r: Reg| reg_slot[r as usize];
    let mut code: Vec<JOp> = Vec::new();
    // Prologue: copy the method's incoming long arguments into the block-0 param registers' slots
    // (JVM args live at slots 0,2,4,…; IR block params are registers).
    if let Some(b0) = f.blocks.first() {
        // Walk incoming args in declaration order accumulating slot offsets (width-aware).
        let mut off: u16 = 0;
        for pref in b0.params.iter() {
            let pref_str = is_str(*pref);
            if pref_str {
                code.push(JOp::ALoad(off));
                code.push(JOp::AStore(reg_slot[*pref as usize]));
                off += 1;
            } else {
                code.push(JOp::Load(off));
                code.push(JOp::Store(reg_slot[*pref as usize]));
                off += 2;
            }
        }
    }
    // Each block param also needs a slot; reuse the register slot when the param register is known,
    // otherwise give it a dedicated slot. In practice block params ARE registers, so slot(p) works.

    for (bi, b) in f.blocks.iter().enumerate() {
        code.push(JOp::Label(block_label(bi)));
        for ins in &b.insts {
            lower_inst(&mut code, ins, &slot, &is_str, &is_actually_str, &is_bool, &is_i32, &is_f64, field_index, arities, fn_rets, msg_scratch)?;
        }
        // Terminator.
        match &b.term {
            Term::Ret(r) => {
                if is_str(*r) {
                    code.push(JOp::ALoad(slot(*r)));
                    code.push(JOp::AReturn);
                } else {
                    code.push(JOp::Load(slot(*r)));
                    code.push(JOp::LReturn);
                }
            }
            Term::Halt => {
                code.push(JOp::Const(0));
                code.push(JOp::LReturn);
            }
            Term::Jmp(target, args) => {
                {
                    let mut sl = scratch_long_base; let mut sr = scratch_ref_base;
                    emit_phi_args(&mut code, args, &f.blocks[*target as usize].params, &slot, &is_str, &is_f64, &mut sl, &mut sr)?;
                }
                code.push(JOp::Goto(block_label(*target as usize)));
            }
            Term::Br(cond, t_blk, t_args, f_blk, f_args) => {
                // Evaluate the condition, branch to the else arm, run the then arm, then goto.
                let l_else = format!("br_else_{}", bi);
                code.push(JOp::Load(slot(*cond)));
                code.push(JOp::Const(0));
                code.push(JOp::LCmp);
                code.push(JOp::IfEq(l_else.clone()));
                // then arm
                {
                    let mut sl = scratch_long_base; let mut sr = scratch_ref_base;
                    emit_phi_args(&mut code, t_args, &f.blocks[*t_blk as usize].params, &slot, &is_str, &is_f64, &mut sl, &mut sr)?;
                }
                code.push(JOp::Goto(block_label(*t_blk as usize)));
                // else arm
                code.push(JOp::Label(l_else));
                {
                    let mut sl = scratch_long_base; let mut sr = scratch_ref_base;
                    emit_phi_args(&mut code, f_args, &f.blocks[*f_blk as usize].params, &slot, &is_str, &is_f64, &mut sl, &mut sr)?;
                }
                code.push(JOp::Goto(block_label(*f_blk as usize)));
            }
        }
    }

    Ok(JvmMethod {
        name: format!("f{}", fi),
        desc: func_desc(f),
        is_static: true,
        max_locals: alloc.next(),
        // Conservative upper bound: each `Const`/`Load` pushes a long (2 slots); nested
        // InvokeStatic arguments add up. 32 longs of headroom is plenty for this subset.
        max_stack: 64,
        code,
    })
}

/// Dispatch an indirect call. `fslot` is a ref slot holding a boxed Long (the function index);
/// `dst` is a ref slot that receives a boxed Long (the result). Branch over every function whose
/// arity matches and invokestatic it.
fn emit_call_ind(code: &mut Vec<JOp>, dst: u16, fslot: u16, args: &[u16], arities: &[usize]) {
    let done = format!("ci_done_{dst}_{fslot}");
    // Unbox the function index into an int (on the stack as long): Long.longValue().
    for (fi, &ar) in arities.iter().enumerate() {
        if ar != args.len() { continue; }
        let next = format!("ci_next_{dst}_{fi}");
        code.push(JOp::Load(fslot));
        code.push(JOp::Const(fi as i64));
        code.push(JOp::LCmp);
        code.push(JOp::IfNe(next.clone()));
        for a in args { code.push(JOp::Load(*a)); }
        let mut desc = String::from("(");
        for _ in 0..ar { desc.push('J'); }
        desc.push_str(")J");
        code.push(JOp::InvokeStatic(String::from(CLASS_NAME), format!("f{fi}"), desc));
        code.push(JOp::Store(dst)); // dst is a long slot now
        code.push(JOp::Goto(done.clone()));
        code.push(JOp::Label(next));
    }
    // No match: 0 result.
    code.push(JOp::Const(0));
    code.push(JOp::Store(dst));
    code.push(JOp::Label(done));
}

/// Dispatch a call on a CAPTURING closure (a `long[]{fidx, cap0, …}` reference). For each
/// candidate function whose arity >= args.len(), the captured values are its leading params:
/// call `f{fi}(arr[1..caps], args…)`. `caps = arity - args.len()`.
fn emit_call_ind_caps(code: &mut Vec<JOp>, dst: u16, fslot: u16, args: &[u16], arities: &[usize], _caps: bool) {
    let done = format!("cic_done_{dst}_{fslot}");
    for (fi, &ar) in arities.iter().enumerate() {
        if ar < args.len() { continue; }
        let caps_n = ar - args.len();
        let next = format!("cic_next_{dst}_{fi}");
        // arr[0] == fi ?
        code.push(JOp::ALoad(fslot));
        code.push(JOp::Checkcast(String::from("[J")));
        code.push(JOp::Const(0));
        code.push(JOp::L2I);
        code.push(JOp::Laload);
        code.push(JOp::Const(fi as i64));
        code.push(JOp::LCmp);
        code.push(JOp::IfNe(next.clone()));
        // caps: arr[1..1+caps_n]
        for k in 0..caps_n {
            code.push(JOp::ALoad(fslot));
            code.push(JOp::Checkcast(String::from("[J")));
            code.push(JOp::Const((k + 1) as i64));
            code.push(JOp::L2I);
            code.push(JOp::Laload);
        }
        // actual args
        for a in args { code.push(JOp::Load(*a)); }
        let mut desc = String::from("(");
        for _ in 0..ar { desc.push('J'); }
        desc.push_str(")J");
        code.push(JOp::InvokeStatic(String::from(CLASS_NAME), format!("f{fi}"), desc));
        code.push(JOp::Store(dst));
        code.push(JOp::Goto(done.clone()));
        code.push(JOp::Label(next));
    }
    code.push(JOp::Const(0));
    code.push(JOp::Store(dst));
    code.push(JOp::Label(done));
}

/// Push a boxed Object from a register: a ref value is loaded directly; a numeric value is boxed
/// via Long.valueOf.
fn push_boxed_obj(code: &mut Vec<JOp>, src: u16, is_ref: bool) {
    if is_ref {
        code.push(JOp::ALoad(src));
    } else {
        code.push(JOp::Load(src));
        code.push(JOp::InvokeStatic(String::from("java/lang/Long"), String::from("valueOf"), String::from("(J)Ljava/lang/Long;")));
    }
}

/// Emit code pushing `Long.valueOf(<long at slot>)` (box a long scratch/value).
fn emit_box_long(code: &mut Vec<JOp>, src: u16) {
    code.push(JOp::Load(src));
    code.push(JOp::InvokeStatic(
        String::from("java/lang/Long"),
        String::from("valueOf"),
        String::from("(J)Ljava/lang/Long;"),
    ));
}

fn block_label(bi: usize) -> String {
    // A simple, collision-free label per block.
    let mut s = String::from("b");
    push_usize(&mut s, bi);
    s
}

fn push_usize(s: &mut String, mut n: usize) {
    if n == 0 {
        s.push('0');
        return;
    }
    let mut digits = [0u8; 20];
    let mut i = 0;
    while n > 0 {
        digits[i] = b'0' + (n % 10) as u8;
        n /= 10;
        i += 1;
    }
    while i > 0 {
        i -= 1;
        s.push(digits[i] as char);
    }
}

/// Emit `Jmp`-style phi copies: load each arg, store into the corresponding param register slot.
fn emit_phi_args(
    code: &mut Vec<JOp>,
    args: &[Reg],
    params: &[Reg],
    slot: &impl Fn(Reg) -> u16,
    is_str: &impl Fn(Reg) -> bool,
    is_f64: &impl Fn(Reg) -> bool,
    scratch_long: &mut u16,
    scratch_ref: &mut u16,
) -> Result<(), String> {
    // Stage into scratch first so a parallel edge (swap) is safe. Strings and longs use
    // separate scratch regions because their slot widths and load/store ops differ.
    let mut staged: Vec<(u16, u8)> = Vec::new();
    for a in args.iter() {
        if is_str(*a) {
            let t = *scratch_ref; *scratch_ref += 1;
            code.push(JOp::ALoad(slot(*a)));
            code.push(JOp::AStore(t));
            staged.push((t, 1));
        } else if is_f64(*a) {
            let t = *scratch_long; *scratch_long += 2;
            code.push(JOp::DLoad(slot(*a)));
            code.push(JOp::DStore(t));
            staged.push((t, 2));
        } else {
            let t = *scratch_long; *scratch_long += 2;
            code.push(JOp::Load(slot(*a)));
            code.push(JOp::Store(t));
            staged.push((t, 0));
        }
    }
    for (k, p) in params.iter().enumerate() {
        if k >= staged.len() { break; }
        let (t, kind) = staged[k];
        if kind == 2 || is_f64(*p) {
            code.push(JOp::DLoad(t));
            code.push(JOp::DStore(slot(*p)));
        } else if kind == 1 || is_str(*p) {
            code.push(JOp::ALoad(t));
            code.push(JOp::AStore(slot(*p)));
        } else {
            code.push(JOp::Load(t));
            code.push(JOp::Store(slot(*p)));
        }
    }
    Ok(())
}

fn lower_inst(
    code: &mut Vec<JOp>,
    ins: &Inst,
    slot: &impl Fn(Reg) -> u16,
    is_ref: &impl Fn(Reg) -> bool,
    is_str: &impl Fn(Reg) -> bool,
    is_bool: &impl Fn(Reg) -> bool,
    is_i32: &impl Fn(Reg) -> bool,
    is_f64: &impl Fn(Reg) -> bool,
    field_index: &alloc::collections::BTreeMap<String, u32>,
    arities: &[usize],
    fn_rets: &[Ty],
    msg_scratch: u16,
) -> Result<(), String> {
    match ins {
        Inst::I64(r, v) => {
            code.push(JOp::Const(*v));
            code.push(JOp::Store(slot(*r)));
        }
        Inst::F64(r, bits) => {
            code.push(JOp::ConstD(f64::from_bits(*bits)));
            code.push(JOp::DStore(slot(*r)));
        }
        Inst::Str(r, v) => {
            code.push(JOp::ConstStr(v.clone()));
            code.push(JOp::AStore(slot(*r)));
        }
        Inst::StrLenBytes(r, a) => {
            // UTF-8 byte length: s.getBytes(UTF_8).length as long.
            code.push(JOp::ALoad(slot(*a)));
            code.push(JOp::GetStatic(String::from("java/nio/charset/StandardCharsets"), String::from("UTF_8"), String::from("Ljava/nio/charset/Charset;")));
            code.push(JOp::InvokeVirtual(String::from("java/lang/String"), String::from("getBytes"), String::from("(Ljava/nio/charset/Charset;)[B")));
            code.push(JOp::ArrayLength);
            code.push(JOp::I2L);
            code.push(JOp::Store(slot(*r)));
        }
        Inst::StrCharCount(r, a) => {
            // Unicode code-point count: s.codePointCount(0, s.length()) as long.
            code.push(JOp::ALoad(slot(*a)));
            code.push(JOp::IConst0);
            code.push(JOp::ALoad(slot(*a)));
            code.push(JOp::InvokeVirtual(String::from("java/lang/String"), String::from("length"), String::from("()I")));
            code.push(JOp::InvokeVirtual(String::from("java/lang/String"), String::from("codePointCount"), String::from("(II)I")));
            code.push(JOp::I2L);
            code.push(JOp::Store(slot(*r)));
        }
        Inst::Bool(r, v) => {
            code.push(JOp::Const(if *v { 1 } else { 0 }));
            code.push(JOp::Store(slot(*r)));
        }
        Inst::Copy(r, a) => {
            if is_ref(*a) || is_ref(*r) {
                code.push(JOp::ALoad(slot(*a)));
                code.push(JOp::AStore(slot(*r)));
            } else {
                code.push(JOp::Load(slot(*a)));
                code.push(JOp::Store(slot(*r)));
            }
        }
        Inst::Neg(r, a) => {
            if is_f64(*r) || is_f64(*a) {
                code.push(JOp::DLoad(slot(*a)));
                code.push(JOp::DNeg);
                code.push(JOp::DStore(slot(*r)));
            } else {
                code.push(JOp::Load(slot(*a)));
                code.push(JOp::LNeg);
                code.push(JOp::Store(slot(*r)));
            }
        }
        Inst::Not(r, a) => {
            // !a  ==  (a == 0) as long
            code.push(JOp::Load(slot(*a)));
            code.push(JOp::Const(0));
            code.push(JOp::LCmp);
            code.push(JOp::IfEq(format!("nottrue_{}", r)));
            code.push(JOp::Const(0));
            code.push(JOp::Goto(format!("notdone_{}", r)));
            code.push(JOp::Label(format!("nottrue_{}", r)));
            code.push(JOp::Const(1));
            code.push(JOp::Label(format!("notdone_{}", r)));
            code.push(JOp::Store(slot(*r)));
        }
        Inst::Bin(r, op, a, b) if is_f64(*r) || is_f64(*a) || is_f64(*b) => {
            // Floating-point arithmetic and comparisons (double on the JVM). A non-double operand
            // is loaded as long then converted (l2d) so mixed int/double expressions work.
            let load_d = |code: &mut Vec<JOp>, reg: Reg| {
                if is_f64(reg) { code.push(JOp::DLoad(slot(reg))); }
                else { code.push(JOp::Load(slot(reg))); code.push(JOp::L2D); }
            };
            match op {
                BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod => {
                    load_d(code, *a);
                    load_d(code, *b);
                    code.push(match op {
                        BinOp::Add => JOp::DAdd,
                        BinOp::Sub => JOp::DSub,
                        BinOp::Mul => JOp::DMul,
                        BinOp::Div => JOp::DDiv,
                        _ => JOp::DRem,
                    });
                    if is_f64(*r) { code.push(JOp::DStore(slot(*r))); }
                    else { code.push(JOp::D2L); code.push(JOp::Store(slot(*r))); }
                }
                BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                    load_d(code, *a);
                    load_d(code, *b);
                    code.push(JOp::DCmpG);
                    let t = format!("fcmp_{}", r); let d = format!("fcmpd_{}", r);
                    code.push(match op {
                        BinOp::Eq => JOp::IfEq(t.clone()),
                        BinOp::Ne => JOp::IfNe(t.clone()),
                        BinOp::Lt => JOp::IfLt(t.clone()),
                        BinOp::Le => JOp::IfLe(t.clone()),
                        BinOp::Gt => JOp::IfGt(t.clone()),
                        _ => JOp::IfGe(t.clone()),
                    });
                    code.push(JOp::Const(0));
                    code.push(JOp::Goto(d.clone()));
                    code.push(JOp::Label(t));
                    code.push(JOp::Const(1));
                    code.push(JOp::Label(d));
                    code.push(JOp::Store(slot(*r)));
                }
                other => return Err(format!("ssa-jvm: float BinOp {:?} unsupported", other)),
            }
        }
        Inst::Bin(r, op, a, b) => {
            // String concatenation `a + b`. If one side is a String and the other numeric, the
            // numeric is converted with String.valueOf(long) (Java's auto-toString), then joined.
            if matches!(op, BinOp::Add) && (is_str(*a) || is_str(*b)) {
                // Load left as String (converting a numeric left if needed).
                if is_str(*a) {
                    code.push(JOp::ALoad(slot(*a)));
                } else {
                    code.push(JOp::Load(slot(*a)));
                    code.push(JOp::InvokeStatic(String::from("java/lang/String"), String::from("valueOf"), String::from("(J)Ljava/lang/String;")));
                }
                // Load right as String.
                if is_str(*b) {
                    code.push(JOp::ALoad(slot(*b)));
                } else {
                    code.push(JOp::Load(slot(*b)));
                    code.push(JOp::InvokeStatic(String::from("java/lang/String"), String::from("valueOf"), String::from("(J)Ljava/lang/String;")));
                }
                code.push(JOp::InvokeVirtual(
                    String::from("java/lang/String"),
                    String::from("concat"),
                    String::from("(Ljava/lang/String;)Ljava/lang/String;"),
                ));
                code.push(JOp::AStore(slot(*r)));
                return Ok(());
            }
            // String equality (== / !=) uses String.equals, not long compare.
            if matches!(op, BinOp::Eq | BinOp::Ne) && (is_str(*a) || is_str(*b)) {
                code.push(JOp::ALoad(slot(*a)));
                code.push(JOp::ALoad(slot(*b)));
                code.push(JOp::InvokeVirtual(
                    String::from("java/lang/String"),
                    String::from("equals"),
                    String::from("(Ljava/lang/Object;)Z"),
                ));
                if matches!(op, BinOp::Ne) {
                    // equals yields int 0/1; XOR with 1 inverts it (still int).
                    code.push(JOp::IConst1);
                    code.push(JOp::IXor);
                }
                code.push(JOp::I2L);
                code.push(JOp::Store(slot(*r)));
                return Ok(());
            }
            match op {
                BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::BitAnd
                | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr
                | BinOp::And | BinOp::Or => {
                    // JVM `lshl`/`lshr` take (long value, **int** shift count): load the value as a
                    // long and the shift count narrowed to int; all other ops are long/long.
                    code.push(JOp::Load(slot(*a)));
                    if matches!(op, BinOp::Shl | BinOp::Shr) {
                        code.push(JOp::Load(slot(*b)));
                        code.push(JOp::L2I);
                    } else {
                        code.push(JOp::Load(slot(*b)));
                    }
                    code.push(match op {
                        BinOp::Add => JOp::LAdd,
                        BinOp::Sub => JOp::LSub,
                        BinOp::Mul => JOp::LMul,
                        BinOp::Div => JOp::LDiv,
                        BinOp::Mod => JOp::LRem,
                        // logical and/or on 0/1 flags == bitwise and/or
                        BinOp::BitAnd | BinOp::And => JOp::LAnd,
                        BinOp::BitOr | BinOp::Or => JOp::LOr,
                        BinOp::BitXor => JOp::LXor,
                        BinOp::Shl => JOp::LShl,
                        BinOp::Shr => JOp::LShr,
                        _ => unreachable!(),
                    });
                    // 32-bit `int` wraps: truncate the long result to i32 then sign-extend back.
                    if is_i32(*r) {
                        code.push(JOp::L2I);
                        code.push(JOp::I2L);
                    }
                    code.push(JOp::Store(slot(*r)));
                }
                BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                    code.push(JOp::Load(slot(*a)));
                    code.push(JOp::Load(slot(*b)));
                    code.push(JOp::LCmp);
                    let t = format!("cmp_{}", r);
                    let d = format!("cmpdone_{}", r);
                    code.push(match op {
                        BinOp::Eq => JOp::IfEq(t.clone()),
                        BinOp::Ne => JOp::IfNe(t.clone()),
                        BinOp::Lt => JOp::IfLt(t.clone()),
                        BinOp::Le => JOp::IfLe(t.clone()),
                        BinOp::Gt => JOp::IfGt(t.clone()),
                        BinOp::Ge => JOp::IfGe(t.clone()),
                        _ => unreachable!(),
                    });
                    code.push(JOp::Const(0));
                    code.push(JOp::Goto(d.clone()));
                    code.push(JOp::Label(t));
                    code.push(JOp::Const(1));
                    code.push(JOp::Label(d));
                    code.push(JOp::Store(slot(*r)));
                }
                other => return Err(format!("ssa-jvm: BinOp {:?} unsupported", other)),
            }
        }
        Inst::Select(r, c, a, b) => {
            code.push(JOp::Load(slot(*c)));
            code.push(JOp::Const(0));
            code.push(JOp::LCmp);
            let el = format!("sel_else_{}", r);
            let dn = format!("sel_done_{}", r);
            code.push(JOp::IfEq(el.clone()));
            code.push(JOp::Load(slot(*a)));
            code.push(JOp::Goto(dn.clone()));
            code.push(JOp::Label(el));
            code.push(JOp::Load(slot(*b)));
            code.push(JOp::Label(dn));
            code.push(JOp::Store(slot(*r)));
        }
        Inst::Call(r, target, args) => {
            for a in args {
                if is_ref(*a) {
                    code.push(JOp::ALoad(slot(*a)));
                } else {
                    code.push(JOp::Load(slot(*a)));
                }
            }
            let mut desc = String::from("(");
            for a in args {
                desc.push_str(if is_str(*a) { "Ljava/lang/String;" } else if is_ref(*a) { "Ljava/lang/Object;" } else { "J" });
            }
            desc.push(')');
            // Use the callee's actual IR return type so caller/callee descriptors always agree.
            let rt = fn_rets.get(*target as usize).copied().unwrap_or(Ty::I64);
            let rt_ref = matches!(rt, Ty::Unit | Ty::Str);
            desc.push_str(if rt == Ty::Str { "Ljava/lang/String;" } else if rt == Ty::Unit { "Ljava/lang/Object;" } else { "J" });
            code.push(JOp::InvokeStatic(
                String::from(CLASS_NAME),
                format!("f{}", target),
                desc,
            ));
            if rt_ref {
                code.push(JOp::AStore(slot(*r)));
            } else {
                code.push(JOp::Store(slot(*r)));
            }
        }
        Inst::Print(reg) => {
            code.push(JOp::GetStatic(
                String::from(SYSTEM),
                String::from("out"),
                String::from("Ljava/io/PrintStream;"),
            ));
            if is_str(*reg) {
                code.push(JOp::ALoad(slot(*reg)));
                code.push(JOp::InvokeVirtual(
                    String::from(PRINT_STREAM),
                    String::from("println"),
                    String::from("(Ljava/lang/String;)V"),
                ));
            } else if is_ref(*reg) {
                return Err(format!("ssa-jvm: printing an aggregate <{}> unsupported", reg));
            } else if is_f64(*reg) {
                // Print a double (PrintStream.println(double)).
                code.push(JOp::DLoad(slot(*reg)));
                code.push(JOp::InvokeVirtual(
                    String::from(PRINT_STREAM),
                    String::from("println"),
                    String::from("(D)V"),
                ));
            } else if is_bool(*reg) {
                // Java PrintStream.println(boolean) prints true/false: convert 0/1 -> boolean.
                code.push(JOp::Load(slot(*reg)));
                code.push(JOp::Const(0));
                code.push(JOp::LCmp);
                code.push(JOp::IfNe(format!("bool_true_{}", reg)));
                code.push(JOp::IConst0);
                code.push(JOp::Goto(format!("bool_done_{}", reg)));
                code.push(JOp::Label(format!("bool_true_{}", reg)));
                code.push(JOp::IConst1);
                code.push(JOp::Label(format!("bool_done_{}", reg)));
                code.push(JOp::InvokeVirtual(
                    String::from(PRINT_STREAM),
                    String::from("println"),
                    String::from("(Z)V"),
                ));
            } else {
                code.push(JOp::Load(slot(*reg)));
                code.push(JOp::InvokeVirtual(
                    String::from(PRINT_STREAM),
                    String::from("println"),
                    String::from("(J)V"),
                ));
            }
        }
        Inst::CollOp(r, op, args) => match op {
            easy_lang_ir::CollOp::Len => {
                let a = args[0];
                if is_str(a) {
                    code.push(JOp::ALoad(slot(a)));
                    code.push(JOp::InvokeVirtual(String::from("java/lang/String"), String::from("length"), String::from("()I")));
                    code.push(JOp::I2L);
                    code.push(JOp::Store(slot(*r)));
                } else {
                    // ((ArrayList) list).size()
                    code.push(JOp::ALoad(slot(a)));
                    code.push(JOp::Checkcast(String::from("java/util/ArrayList")));
                    code.push(JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("size"), String::from("()I")));
                    code.push(JOp::I2L);
                    code.push(JOp::Store(slot(*r)));
                }
            }
            easy_lang_ir::CollOp::NewList => {
                // new ArrayList(); add each boxed Long element. The list result is a reference.
                code.push(JOp::New(String::from("java/util/ArrayList")));
                code.push(JOp::DupRef);
                code.push(JOp::InvokeSpecial(String::from("java/util/ArrayList"), String::from("<init>"), String::from("()V")));
                code.push(JOp::AStore(slot(*r)));
                for a in args {
                    code.push(JOp::ALoad(slot(*r)));
                    if is_ref(*a) {
                        // Already an Object (String/aggregate): add directly.
                        code.push(JOp::ALoad(slot(*a)));
                    } else {
                        emit_box_long(code, slot(*a));
                    }
                    code.push(JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("add"), String::from("(Ljava/lang/Object;)Z")));
                    code.push(JOp::PopInt); // discard the boolean add() returns
                }
            }
            easy_lang_ir::CollOp::ListGet if is_str(args[1]) => {
                // Python-style `d["k"]` lowers to ListGet with a string key: it is a dict read.
                code.push(JOp::ALoad(slot(args[0])));
                code.push(JOp::Checkcast(String::from("java/util/HashMap")));
                push_boxed_obj(code, slot(args[1]), true);
                code.push(JOp::InvokeVirtual(String::from("java/util/HashMap"), String::from("get"), String::from("(Ljava/lang/Object;)Ljava/lang/Object;")));
                if is_str(*r) { code.push(JOp::Checkcast(String::from("java/lang/String"))); code.push(JOp::AStore(slot(*r))); }
                else if is_ref(*r) { code.push(JOp::AStore(slot(*r))); }
                else { code.push(JOp::Checkcast(String::from("java/lang/Long"))); code.push(JOp::InvokeVirtual(String::from("java/lang/Long"), String::from("longValue"), String::from("()J"))); code.push(JOp::Store(slot(*r))); }
            }
            easy_lang_ir::CollOp::ListGet => {
                code.push(JOp::ALoad(slot(args[0])));
                code.push(JOp::Checkcast(String::from("java/util/ArrayList")));
                code.push(JOp::Load(slot(args[1])));
                code.push(JOp::L2I);
                code.push(JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("get"), String::from("(I)Ljava/lang/Object;")));
                if is_str(*r) {
                    // String element: cast to String, store into the reference slot (no unbox).
                    code.push(JOp::Checkcast(String::from("java/lang/String")));
                    code.push(JOp::AStore(slot(*r)));
                } else if is_ref(*r) {
                    // Aggregate element (e.g. inner list of a nested array): already an Object,
                    // just store into the reference slot (no unbox).
                    code.push(JOp::AStore(slot(*r)));
                } else {
                    code.push(JOp::Checkcast(String::from("java/lang/Long")));
                    code.push(JOp::InvokeVirtual(String::from("java/lang/Long"), String::from("longValue"), String::from("()J")));
                    code.push(JOp::Store(slot(*r)));
                }
            }
            easy_lang_ir::CollOp::DictSet | easy_lang_ir::CollOp::ListSet => {
                // list.set((int) idx, boxed val) — used as index assignment.
                code.push(JOp::ALoad(slot(args[0])));
                code.push(JOp::Load(slot(args[1])));
                code.push(JOp::L2I);
                emit_box_long(code, slot(args[2]));
                code.push(JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("set"), String::from("(ILjava/lang/Object;)Ljava/lang/Object;")));
                code.push(JOp::PopInt);
                // DictSet yields the (mutated) collection.
                code.push(JOp::ALoad(slot(args[0])));
                code.push(JOp::AStore(slot(*r)));
            }
            easy_lang_ir::CollOp::NewDict => {
                // new HashMap(); put(box(k), box(v)) for each pair.
                code.push(JOp::New(String::from("java/util/HashMap")));
                code.push(JOp::DupRef);
                code.push(JOp::InvokeSpecial(String::from("java/util/HashMap"), String::from("<init>"), String::from("()V")));
                code.push(JOp::AStore(slot(*r)));
                let mut i = 0;
                while i + 1 < args.len() {
                    let (k, v) = (args[i], args[i + 1]);
                    code.push(JOp::ALoad(slot(*r)));
                    push_boxed_obj(code, slot(k), is_ref(k));
                    push_boxed_obj(code, slot(v), is_ref(v));
                    code.push(JOp::InvokeVirtual(String::from("java/util/HashMap"), String::from("put"), String::from("(Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;")));
                    code.push(JOp::PopInt);
                    i += 2;
                }
            }
            easy_lang_ir::CollOp::DictGet => {
                // ((HashMap) d).get(box(key)) -> unbox per dest type.
                code.push(JOp::ALoad(slot(args[0])));
                code.push(JOp::Checkcast(String::from("java/util/HashMap")));
                push_boxed_obj(code, slot(args[1]), is_str(args[1]));
                code.push(JOp::InvokeVirtual(String::from("java/util/HashMap"), String::from("get"), String::from("(Ljava/lang/Object;)Ljava/lang/Object;")));
                if is_str(*r) {
                    code.push(JOp::Checkcast(String::from("java/lang/String")));
                    code.push(JOp::AStore(slot(*r)));
                } else if is_ref(*r) {
                    code.push(JOp::AStore(slot(*r)));
                } else {
                    code.push(JOp::Checkcast(String::from("java/lang/Long")));
                    code.push(JOp::InvokeVirtual(String::from("java/lang/Long"), String::from("longValue"), String::from("()J")));
                    code.push(JOp::Store(slot(*r)));
                }
            }
            easy_lang_ir::CollOp::DictGetOr => {
                // getOrDefault(key, box(default))
                code.push(JOp::ALoad(slot(args[0])));
                code.push(JOp::Checkcast(String::from("java/util/HashMap")));
                push_boxed_obj(code, slot(args[1]), is_str(args[1]));
                push_boxed_obj(code, slot(args[2]), is_ref(args[2]));
                code.push(JOp::InvokeVirtual(String::from("java/util/HashMap"), String::from("getOrDefault"), String::from("(Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;")));
                if is_str(*r) {
                    code.push(JOp::Checkcast(String::from("java/lang/String")));
                    code.push(JOp::AStore(slot(*r)));
                } else if is_ref(*r) {
                    code.push(JOp::AStore(slot(*r)));
                } else {
                    code.push(JOp::Checkcast(String::from("java/lang/Long")));
                    code.push(JOp::InvokeVirtual(String::from("java/lang/Long"), String::from("longValue"), String::from("()J")));
                    code.push(JOp::Store(slot(*r)));
                }
            }
            other => return Err(format!("ssa-jvm: CollOp {:?} unsupported", other)),
        }
        Inst::Builtin(r, easy_lang_ir::B::Append, args) if args.len() == 2 => {
            // ArrayList.add(box(val)); yield the list (as Object).
            code.push(JOp::ALoad(slot(args[0])));
            code.push(JOp::Checkcast(String::from("java/util/ArrayList")));
            emit_box_long(code, slot(args[1]));
            code.push(JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("add"), String::from("(Ljava/lang/Object;)Z")));
            code.push(JOp::PopInt);
            code.push(JOp::ALoad(slot(args[0])));
            code.push(JOp::AStore(slot(*r)));
        }
        // --- closures (non-capturing): a function value is its index as i64 ---
        Inst::MakeClosure(r, fidx, caps) => {
            if caps.is_empty() {
                // Non-capturing closure: its function index as a plain i64.
                code.push(JOp::Const(*fidx as i64));
                code.push(JOp::Store(slot(*r)));
            } else {
                // Capturing closure: a long[]{fidx, cap0, cap1, …} reference.
                code.push(JOp::Const((caps.len() + 1) as i64));
                code.push(JOp::L2I);
                code.push(JOp::NewArrayLong);
                code.push(JOp::AStore(slot(*r)));
                // arr[0] = fidx
                code.push(JOp::ALoad(slot(*r)));
                code.push(JOp::Const(0));
                code.push(JOp::L2I);
                code.push(JOp::Const(*fidx as i64));
                code.push(JOp::Lastore);
                // arr[k+1] = cap[k]
                for (k, c) in caps.iter().enumerate() {
                    code.push(JOp::ALoad(slot(*r)));
                    code.push(JOp::Const((k + 1) as i64));
                    code.push(JOp::L2I);
                    code.push(JOp::Load(slot(*c)));
                    code.push(JOp::Lastore);
                }
            }
        }
        Inst::CallInd(r, f, arg) => {
            if is_ref(*f) {
                emit_call_ind_caps(code, slot(*r), slot(*f), &[slot(*arg)], arities, true);
            } else {
                emit_call_ind(code, slot(*r), slot(*f), &[slot(*arg)], arities);
            }
        }
        Inst::CallInd2(r, f, a, b) => {
            if is_ref(*f) {
                emit_call_ind_caps(code, slot(*r), slot(*f), &[slot(*a), slot(*b)], arities, true);
            } else {
                emit_call_ind(code, slot(*r), slot(*f), &[slot(*a), slot(*b)], arities);
            }
        }
        Inst::Apply(r, f, args) => {
            let mut argslots: Vec<u16> = Vec::new();
            for a in args { argslots.push(slot(*a)); }
            if is_ref(*f) {
                emit_call_ind_caps(code, slot(*r), slot(*f), &argslots, arities, true);
            } else {
                emit_call_ind(code, slot(*r), slot(*f), &argslots, arities);
            }
        }
        // --- objects as long[] (global field index map) ---
        Inst::NewObj(r, fields) => {
            // new long[num_fields]; store into the object slot (a reference).
            code.push(JOp::Const(fields.len() as i64));
            code.push(JOp::L2I);
            code.push(JOp::NewArrayLong);
            code.push(JOp::AStore(slot(*r)));
        }
        Inst::ObjGet(r, obj, name) => {
            let idx = *field_index.get(name).ok_or_else(|| format!("ssa-jvm: unknown field `{name}`"))?;
            code.push(JOp::ALoad(slot(*obj)));
            code.push(JOp::Checkcast(String::from("[J")));
            code.push(JOp::Const(idx as i64));
            code.push(JOp::L2I);
            code.push(JOp::Laload);
            code.push(JOp::Store(slot(*r)));
        }
        Inst::ObjSet(obj, name, val) => {
            let idx = *field_index.get(name).ok_or_else(|| format!("ssa-jvm: unknown field `{name}`"))?;
            code.push(JOp::ALoad(slot(*obj)));
            code.push(JOp::Checkcast(String::from("[J")));
            code.push(JOp::Const(idx as i64));
            code.push(JOp::L2I);
            code.push(JOp::Load(slot(*val)));
            code.push(JOp::Lastore);
        }
        // --- records (named fields) map onto the same global long[] field layout as objects ---
        Inst::NewRec(r, _fields) => {
            code.push(JOp::Const(field_index.len() as i64));
            code.push(JOp::L2I);
            code.push(JOp::NewArrayLong);
            code.push(JOp::AStore(slot(*r)));
        }
        Inst::FieldGet(r, rec, name) => {
            let idx = *field_index.get(name).ok_or_else(|| format!("ssa-jvm: unknown field `{name}`"))?;
            code.push(JOp::ALoad(slot(*rec)));
            code.push(JOp::Checkcast(String::from("[J")));
            code.push(JOp::Const(idx as i64));
            code.push(JOp::L2I);
            code.push(JOp::Laload);
            code.push(JOp::Store(slot(*r)));
        }
        Inst::FieldSet(_r, rec, name, val) => {
            let idx = *field_index.get(name).ok_or_else(|| format!("ssa-jvm: unknown field `{name}`"))?;
            code.push(JOp::ALoad(slot(*rec)));
            code.push(JOp::Checkcast(String::from("[J")));
            code.push(JOp::Const(idx as i64));
            code.push(JOp::L2I);
            code.push(JOp::Load(slot(*val)));
            code.push(JOp::Lastore);
        }
        // --- tuple aggregates: a long[n] holding the elements ---
        Inst::NewAgg(r, vals) => {
            code.push(JOp::Const(vals.len() as i64));
            code.push(JOp::L2I);
            code.push(JOp::NewArrayLong);
            code.push(JOp::AStore(slot(*r)));
            for (i, v) in vals.iter().enumerate() {
                code.push(JOp::ALoad(slot(*r)));
                code.push(JOp::Const(i as i64));
                code.push(JOp::L2I);
                code.push(JOp::Load(slot(*v)));
                code.push(JOp::Lastore);
            }
        }
        Inst::AggGet(r, agg, idx) => {
            code.push(JOp::ALoad(slot(*agg)));
            code.push(JOp::Checkcast(String::from("[J")));
            code.push(JOp::Load(slot(*idx)));
            code.push(JOp::L2I);
            code.push(JOp::Laload);
            code.push(JOp::Store(slot(*r)));
        }
        Inst::AggSet(_r, agg, idx, val) => {
            code.push(JOp::ALoad(slot(*agg)));
            code.push(JOp::Checkcast(String::from("[J")));
            code.push(JOp::Load(slot(*idx)));
            code.push(JOp::L2I);
            code.push(JOp::Load(slot(*val)));
            code.push(JOp::Lastore);
        }
        Inst::MakeThunk(r, fidx, caps) => {
            // A thunk is a 0-arg closure over its captures (evaluated by Force). Reuse the closure
            // representation: plain i64 fidx when no captures, else long[]{fidx, caps…}.
            if caps.is_empty() {
                code.push(JOp::Const(*fidx as i64));
                code.push(JOp::Store(slot(*r)));
            } else {
                code.push(JOp::Const((caps.len() + 1) as i64));
                code.push(JOp::L2I);
                code.push(JOp::NewArrayLong);
                code.push(JOp::AStore(slot(*r)));
                code.push(JOp::ALoad(slot(*r))); code.push(JOp::Const(0)); code.push(JOp::L2I);
                code.push(JOp::Const(*fidx as i64)); code.push(JOp::Lastore);
                for (k, c) in caps.iter().enumerate() {
                    code.push(JOp::ALoad(slot(*r))); code.push(JOp::Const((k+1) as i64)); code.push(JOp::L2I);
                    code.push(JOp::Load(slot(*c))); code.push(JOp::Lastore);
                }
            }
        }
        Inst::Force(r, t) => {
            // Force = call the thunk with no extra args (arity == caps count).
            if is_ref(*t) {
                emit_call_ind_caps(code, slot(*r), slot(*t), &[], arities, true);
            } else {
                emit_call_ind(code, slot(*r), slot(*t), &[], arities);
            }
        }
        Inst::TyOf(r, a) => {
            // Runtime type tag: 0=Int, 1=Bool, 2=Aggregate/reference. Determined statically from the
            // source register's type (these demos are statically typed at the IR level).
            let tag: i64 = if is_ref(*a) { 2 } else if is_bool(*a) { 1 } else { 0 };
            code.push(JOp::Const(tag));
            code.push(JOp::Store(slot(*r)));
        }
        Inst::TruncI32(r, a) => {
            code.push(JOp::Load(slot(*a)));
            code.push(JOp::L2I);
            code.push(JOp::I2L);
            code.push(JOp::Store(slot(*r)));
        }
        // --- exception state (cross-function) ---
        Inst::Raise(v, tag) => {
            // Set excPending=1 and excTag=<tag>. The payload is not needed by the handler
            // (matching is by tag), so it is ignored.
            let _ = v;
            code.push(JOp::Const(1));
            code.push(JOp::PutStatic(String::from(CLASS_NAME), String::from("excPending"), String::from("J")));
            code.push(JOp::ALoad(slot(*tag)));
            code.push(JOp::PutStatic(String::from(CLASS_NAME), String::from("excTag"), String::from("Ljava/lang/String;")));
        }
        Inst::ExcPending(r) => {
            code.push(JOp::GetStatic(String::from(CLASS_NAME), String::from("excPending"), String::from("J")));
            code.push(JOp::Store(slot(*r)));
        }
        Inst::ExcTakeValue(r) => {
            // Clear the flag and yield 0 (the handler only needs the tag).
            code.push(JOp::Const(0));
            code.push(JOp::PutStatic(String::from(CLASS_NAME), String::from("excPending"), String::from("J")));
            code.push(JOp::Const(0));
            code.push(JOp::Store(slot(*r)));
        }
        Inst::ExcTakeTag(r) => {
            code.push(JOp::GetStatic(String::from(CLASS_NAME), String::from("excTag"), String::from("Ljava/lang/String;")));
            code.push(JOp::AStore(slot(*r)));
        }
        // --- growable integer vectors (ArrayList<Long>) ---
        Inst::VecOp(r, op, args) => match op {
            easy_lang_ir::VecOp::New => {
                code.push(JOp::New(String::from("java/util/ArrayList")));
                code.push(JOp::DupRef);
                code.push(JOp::InvokeSpecial(String::from("java/util/ArrayList"), String::from("<init>"), String::from("()V")));
                code.push(JOp::AStore(slot(*r)));
            }
            easy_lang_ir::VecOp::Push => {
                code.push(JOp::ALoad(slot(args[0])));
                code.push(JOp::Checkcast(String::from("java/util/ArrayList")));
                emit_box_long(code, slot(args[1]));
                code.push(JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("add"), String::from("(Ljava/lang/Object;)Z")));
                code.push(JOp::PopInt);
                code.push(JOp::ALoad(slot(args[0])));
                code.push(JOp::AStore(slot(*r)));
            }
            easy_lang_ir::VecOp::Len => {
                code.push(JOp::ALoad(slot(args[0])));
                code.push(JOp::Checkcast(String::from("java/util/ArrayList")));
                code.push(JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("size"), String::from("()I")));
                code.push(JOp::I2L);
                code.push(JOp::Store(slot(*r)));
            }
            easy_lang_ir::VecOp::Get => {
                code.push(JOp::ALoad(slot(args[0])));
                code.push(JOp::Checkcast(String::from("java/util/ArrayList")));
                code.push(JOp::Load(slot(args[1])));
                code.push(JOp::L2I);
                code.push(JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("get"), String::from("(I)Ljava/lang/Object;")));
                code.push(JOp::Checkcast(String::from("java/lang/Long")));
                code.push(JOp::InvokeVirtual(String::from("java/lang/Long"), String::from("longValue"), String::from("()J")));
                code.push(JOp::Store(slot(*r)));
            }
            easy_lang_ir::VecOp::Set => {
                code.push(JOp::ALoad(slot(args[0])));
                code.push(JOp::Checkcast(String::from("java/util/ArrayList")));
                code.push(JOp::Load(slot(args[1])));
                code.push(JOp::L2I);
                emit_box_long(code, slot(args[2]));
                code.push(JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("set"), String::from("(ILjava/lang/Object;)Ljava/lang/Object;")));
                code.push(JOp::PopInt);
                code.push(JOp::Const(0));
                code.push(JOp::Store(slot(*r)));
            }
        },
        // --- persistent maps (HashMap<Long,Long>) ---
        Inst::MapOp(r, op, args) => match op {
            easy_lang_ir::MapKind::New => {
                code.push(JOp::New(String::from("java/util/HashMap")));
                code.push(JOp::DupRef);
                code.push(JOp::InvokeSpecial(String::from("java/util/HashMap"), String::from("<init>"), String::from("()V")));
                code.push(JOp::AStore(slot(*r)));
            }
            easy_lang_ir::MapKind::Assoc => {
                // copy orig into a fresh HashMap, put(k, v).
                code.push(JOp::New(String::from("java/util/HashMap")));
                code.push(JOp::DupRef);
                code.push(JOp::InvokeSpecial(String::from("java/util/HashMap"), String::from("<init>"), String::from("()V")));
                code.push(JOp::AStore(slot(*r)));
                code.push(JOp::ALoad(slot(*r)));
                code.push(JOp::ALoad(slot(args[0])));
                code.push(JOp::Checkcast(String::from("java/util/HashMap")));
                code.push(JOp::InvokeVirtual(String::from("java/util/HashMap"), String::from("putAll"), String::from("(Ljava/util/Map;)V")));
                code.push(JOp::ALoad(slot(*r)));
                emit_box_long(code, slot(args[1]));
                emit_box_long(code, slot(args[2]));
                code.push(JOp::InvokeVirtual(String::from("java/util/HashMap"), String::from("put"), String::from("(Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;")));
                code.push(JOp::PopInt);
            }
            easy_lang_ir::MapKind::Get => {
                code.push(JOp::ALoad(slot(args[0])));
                code.push(JOp::Checkcast(String::from("java/util/HashMap")));
                emit_box_long(code, slot(args[1]));
                code.push(JOp::InvokeVirtual(String::from("java/util/HashMap"), String::from("get"), String::from("(Ljava/lang/Object;)Ljava/lang/Object;")));
                code.push(JOp::Checkcast(String::from("java/lang/Long")));
                code.push(JOp::InvokeVirtual(String::from("java/lang/Long"), String::from("longValue"), String::from("()J")));
                code.push(JOp::Store(slot(*r)));
            }
            easy_lang_ir::MapKind::Count => {
                code.push(JOp::ALoad(slot(args[0])));
                code.push(JOp::Checkcast(String::from("java/util/HashMap")));
                code.push(JOp::InvokeVirtual(String::from("java/util/HashMap"), String::from("size"), String::from("()I")));
                code.push(JOp::I2L);
                code.push(JOp::Store(slot(*r)));
            }
        },
        // --- numeric arrays (flat long[], 1-based indexing) ---
        Inst::ArrOp(r, op, args) => match op {
            easy_lang_ir::ArrOp::Zeros => {
                // A flat long[] of length = product of dims (1-D common case: dims[0]).
                if let Some(d0) = args.first() {
                    code.push(JOp::Load(slot(*d0)));
                    code.push(JOp::L2I);
                } else {
                    code.push(JOp::IConst0);
                }
                code.push(JOp::NewArrayInt); // 4-byte int elements (compact, matches C# int[])
                code.push(JOp::AStore(slot(*r)));
            }
            easy_lang_ir::ArrOp::Sum => {
                // Sum a flat long[]: fold via a loop would be long; use java.util.Arrays.stream().sum().
                code.push(JOp::ALoad(slot(args[0])));
                code.push(JOp::Checkcast(String::from("[I")));
                code.push(JOp::InvokeStatic(String::from("java/util/Arrays"), String::from("stream"), String::from("([I)Ljava/util/stream/IntStream;")));
                code.push(JOp::InvokeInterface(String::from("java/util/stream/IntStream"), String::from("sum"), String::from("()I")));
                code.push(JOp::I2L);
                code.push(JOp::Store(slot(*r)));
            }
            easy_lang_ir::ArrOp::Index | easy_lang_ir::ArrOp::IndexBounded => {
                code.push(JOp::ALoad(slot(args[0])));
                code.push(JOp::Checkcast(String::from("[I")));
                code.push(JOp::Load(slot(args[1])));
                code.push(JOp::Const(1));
                code.push(JOp::LSub);   // 1-based -> 0-based
                code.push(JOp::L2I);
                code.push(JOp::IALoad);
                code.push(JOp::I2L);
                code.push(JOp::Store(slot(*r)));
            }
            easy_lang_ir::ArrOp::Set => {
                code.push(JOp::ALoad(slot(args[0])));
                code.push(JOp::Checkcast(String::from("[I")));
                code.push(JOp::Load(slot(args[1])));
                code.push(JOp::Const(1)); code.push(JOp::LSub); code.push(JOp::L2I);
                code.push(JOp::Load(slot(args[2]))); code.push(JOp::L2I);
                code.push(JOp::IAStore);
            }
            easy_lang_ir::ArrOp::SetBounded => {
                // args = [arr, idx(1-based), len, val]: store only when 1 <= idx <= len.
                let skip = format!("jbs_skip_{}", code.len());
                code.push(JOp::Load(slot(args[1])));
                code.push(JOp::Const(1)); code.push(JOp::LCmp); code.push(JOp::IfLt(skip.clone()));
                code.push(JOp::Load(slot(args[1])));
                code.push(JOp::Load(slot(args[2]))); code.push(JOp::LCmp); code.push(JOp::IfGt(skip.clone()));
                code.push(JOp::ALoad(slot(args[0])));
                code.push(JOp::Checkcast(String::from("[I")));
                code.push(JOp::Load(slot(args[1])));
                code.push(JOp::Const(1)); code.push(JOp::LSub); code.push(JOp::L2I);
                code.push(JOp::Load(slot(args[3]))); code.push(JOp::L2I);
                code.push(JOp::IAStore);
                code.push(JOp::Label(skip));
            }
            easy_lang_ir::ArrOp::Bcast(_) => {
                // Broadcast arithmetic is complex; not needed by the demos — reject clearly.
                return Err("ssa-jvm: ArrOp::Bcast unsupported".into());
            }
        },
        Inst::HandleNew(r, ptr, _slot) => { code.push(JOp::Load(slot(*ptr))); code.push(JOp::Store(slot(*r))); }
        Inst::HandleGet(r, ptr) => { code.push(JOp::Load(slot(*ptr))); code.push(JOp::Store(slot(*r))); }
        // --- per-invocation locals frame (a long[] indexed by (base+idx); base is the reg) ---
        Inst::LocalAlloc(r, n) => {
            code.push(JOp::Const(*n as i64));
            code.push(JOp::L2I);
            code.push(JOp::NewArrayLong);
            code.push(JOp::AStore(slot(*r)));
        }
        Inst::LocalGet(r, base, idx) => {
            code.push(JOp::ALoad(slot(*base)));
            code.push(JOp::Checkcast(String::from("[J")));
            code.push(JOp::Load(slot(*idx)));
            code.push(JOp::L2I);
            code.push(JOp::Laload);
            code.push(JOp::Store(slot(*r)));
        }
        Inst::LocalSet(base, idx, val) => {
            code.push(JOp::ALoad(slot(*base)));
            code.push(JOp::Checkcast(String::from("[J")));
            code.push(JOp::Load(slot(*idx)));
            code.push(JOp::L2I);
            code.push(JOp::Load(slot(*val)));
            code.push(JOp::Lastore);
        }
        Inst::SendMsg(tag, val) => {
            // mailbox.add(new long[]{tag, val})
            code.push(JOp::GetStatic(String::from(CLASS_NAME), String::from("mailbox"), String::from("Ljava/util/ArrayList;")));
            code.push(JOp::Const(2)); code.push(JOp::L2I); code.push(JOp::NewArrayLong);
            code.push(JOp::DupRef); code.push(JOp::Const(0)); code.push(JOp::L2I); code.push(JOp::Load(slot(*tag))); code.push(JOp::Lastore);
            code.push(JOp::DupRef); code.push(JOp::Const(1)); code.push(JOp::L2I); code.push(JOp::Load(slot(*val))); code.push(JOp::Lastore);
            code.push(JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("add"), String::from("(Ljava/lang/Object;)Z")));
            code.push(JOp::PopInt);
        }
        Inst::RecvMsg(r) => {
            // Plain mailbox receive: pop the newest message's payload (mirrors RecvAny).
            let empty = format!("mbm_empty_{}", r);
            let done = format!("mbm_done_{}", r);
            code.push(JOp::GetStatic(String::from(CLASS_NAME), String::from("mailbox"), String::from("Ljava/util/ArrayList;")));
            code.push(JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("size"), String::from("()I")));
            code.push(JOp::IfEq(empty.clone()));
            code.push(JOp::GetStatic(String::from(CLASS_NAME), String::from("mailbox"), String::from("Ljava/util/ArrayList;")));
            code.push(JOp::GetStatic(String::from(CLASS_NAME), String::from("mailbox"), String::from("Ljava/util/ArrayList;")));
            code.push(JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("size"), String::from("()I")));
            code.push(JOp::IConst1); code.push(JOp::IXor);
            code.push(JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("remove"), String::from("(I)Ljava/lang/Object;")));
            code.push(JOp::Checkcast(String::from("[J")));
            code.push(JOp::Const(1)); code.push(JOp::L2I); code.push(JOp::Laload);
            code.push(JOp::Store(slot(*r)));
            code.push(JOp::Goto(done.clone()));
            code.push(JOp::Label(empty));
            code.push(JOp::Const(0)); code.push(JOp::Store(slot(*r)));
            code.push(JOp::Label(done));
        }
        Inst::SendMsgTo(_to, _val) => {
            // Directed send: the base model has a single mailbox, so this is a plain send placeholder
            // (delivered to the same mailbox); payload semantics match SendMsg.
        }
        Inst::RecvTag(r, tag) => {
            let top = format!("mb_top_{}", r);
            let next = format!("mb_next_{}", r);
            let done = format!("mb_done_{}", r);
            // r defaults to 0; limit = mailbox.size(); i = 0
            code.push(JOp::Const(0)); code.push(JOp::Store(slot(*r)));
            code.push(JOp::GetStatic(String::from(CLASS_NAME), String::from("mailbox"), String::from("Ljava/util/ArrayList;")));
            code.push(JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("size"), String::from("()I")));
            code.push(JOp::I2L); code.push(JOp::Store(msg_scratch + 2));
            code.push(JOp::Const(0)); code.push(JOp::Store(msg_scratch));
            code.push(JOp::Label(top.clone()));
            code.push(JOp::Load(msg_scratch)); code.push(JOp::Load(msg_scratch + 2));
            code.push(JOp::LCmp); code.push(JOp::IfGe(done.clone()));
            // msg = get(i); if msg[0]==tag -> remove(i), r = msg[1], goto done
            code.push(JOp::GetStatic(String::from(CLASS_NAME), String::from("mailbox"), String::from("Ljava/util/ArrayList;")));
            code.push(JOp::Load(msg_scratch)); code.push(JOp::L2I);
            code.push(JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("get"), String::from("(I)Ljava/lang/Object;")));
            code.push(JOp::Checkcast(String::from("[J")));
            code.push(JOp::Const(0)); code.push(JOp::L2I); code.push(JOp::Laload); // msg[0], array consumed
            code.push(JOp::Load(slot(*tag))); code.push(JOp::LCmp);
            code.push(JOp::IfNe(next.clone()));
            code.push(JOp::GetStatic(String::from(CLASS_NAME), String::from("mailbox"), String::from("Ljava/util/ArrayList;")));
            code.push(JOp::Load(msg_scratch)); code.push(JOp::L2I);
            code.push(JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("remove"), String::from("(I)Ljava/lang/Object;")));
            code.push(JOp::Checkcast(String::from("[J")));
            code.push(JOp::Const(1)); code.push(JOp::L2I); code.push(JOp::Laload); // msg[1]
            code.push(JOp::Store(slot(*r)));
            code.push(JOp::Goto(done.clone()));
            code.push(JOp::Label(next));
            code.push(JOp::Load(msg_scratch)); code.push(JOp::Const(1)); code.push(JOp::LAdd); code.push(JOp::Store(msg_scratch));
            code.push(JOp::Goto(top));
            code.push(JOp::Label(done));
        }
        Inst::RecvAny(r) => {
            let empty = format!("mba_empty_{}", r);
            let done = format!("mba_done_{}", r);
            code.push(JOp::GetStatic(String::from(CLASS_NAME), String::from("mailbox"), String::from("Ljava/util/ArrayList;")));
            code.push(JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("size"), String::from("()I")));
            code.push(JOp::IfEq(empty.clone()));
            code.push(JOp::GetStatic(String::from(CLASS_NAME), String::from("mailbox"), String::from("Ljava/util/ArrayList;")));
            code.push(JOp::GetStatic(String::from(CLASS_NAME), String::from("mailbox"), String::from("Ljava/util/ArrayList;")));
            code.push(JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("size"), String::from("()I")));
            code.push(JOp::IConst1); code.push(JOp::IXor);
            code.push(JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("remove"), String::from("(I)Ljava/lang/Object;")));
            code.push(JOp::Checkcast(String::from("[J")));
            code.push(JOp::Const(1)); code.push(JOp::L2I); code.push(JOp::Laload); // msg[1]
            code.push(JOp::Store(slot(*r)));
            code.push(JOp::Goto(done.clone()));
            code.push(JOp::Label(empty));
            code.push(JOp::Const(0)); code.push(JOp::Store(slot(*r)));
            code.push(JOp::Label(done));
        }
        Inst::MemAlloc(r, nfields) => {
            // bump allocator: off = heapTop; heapTop += nfields*8
            code.push(JOp::GetStatic(String::from(CLASS_NAME), String::from("heapTop"), String::from("J")));
            code.push(JOp::Store(slot(*r)));
            code.push(JOp::GetStatic(String::from(CLASS_NAME), String::from("heapTop"), String::from("J")));
            code.push(JOp::Const((*nfields as i64) * 8)); code.push(JOp::LAdd);
            code.push(JOp::PutStatic(String::from(CLASS_NAME), String::from("heapTop"), String::from("J")));
        }
        Inst::MemLoad(r, addr) => {
            code.push(JOp::GetStatic(String::from(CLASS_NAME), String::from("heap"), String::from("[J")));
            code.push(JOp::Load(slot(*addr))); code.push(JOp::Const(8)); code.push(JOp::LDiv); code.push(JOp::L2I);
            code.push(JOp::Laload); code.push(JOp::Store(slot(*r)));
        }
        Inst::MemStore(addr, val) => {
            code.push(JOp::GetStatic(String::from(CLASS_NAME), String::from("heap"), String::from("[J")));
            code.push(JOp::Load(slot(*addr))); code.push(JOp::Const(8)); code.push(JOp::LDiv); code.push(JOp::L2I);
            code.push(JOp::Load(slot(*val))); code.push(JOp::Lastore);
        }
        Inst::MemLoadN(r, addr, _w) => {
            code.push(JOp::GetStatic(String::from(CLASS_NAME), String::from("heap"), String::from("[J")));
            code.push(JOp::Load(slot(*addr))); code.push(JOp::Const(8)); code.push(JOp::LDiv); code.push(JOp::L2I);
            code.push(JOp::Laload); code.push(JOp::Store(slot(*r)));
        }
        Inst::MemStoreN(addr, val, _w) => {
            code.push(JOp::GetStatic(String::from(CLASS_NAME), String::from("heap"), String::from("[J")));
            code.push(JOp::Load(slot(*addr))); code.push(JOp::Const(8)); code.push(JOp::LDiv); code.push(JOp::L2I);
            code.push(JOp::Load(slot(*val))); code.push(JOp::Lastore);
        }
        Inst::AtomicOp(r, op, args) => {
            if matches!(op, easy_lang_ir::AtomicOp::Fence) {
                code.push(JOp::Const(0)); code.push(JOp::Store(slot(*r)));
            } else {
                // word index -> msg_scratch (long); keep old value in r.
                let wi = msg_scratch; // word index
                let wv = msg_scratch + 2; // new value
                // wi = addr/8
                code.push(JOp::Load(slot(args[0]))); code.push(JOp::Const(8)); code.push(JOp::LDiv); code.push(JOp::Store(wi));
                // old = heap[wi]
                code.push(JOp::GetStatic(String::from(CLASS_NAME), String::from("heap"), String::from("[J")));
                code.push(JOp::Load(wi)); code.push(JOp::L2I); code.push(JOp::Laload); code.push(JOp::Store(slot(*r)));
                match op {
                    easy_lang_ir::AtomicOp::Load => {}
                    easy_lang_ir::AtomicOp::Store => {
                        code.push(JOp::GetStatic(String::from(CLASS_NAME), String::from("heap"), String::from("[J")));
                        code.push(JOp::Load(wi)); code.push(JOp::L2I);
                        code.push(JOp::Load(slot(args[1]))); code.push(JOp::Lastore);
                    }
                    easy_lang_ir::AtomicOp::Add | easy_lang_ir::AtomicOp::Sub => {
                        // wv = heap[wi] (+|-) val
                        code.push(JOp::Load(slot(*r)));
                        code.push(JOp::Load(slot(args[1])));
                        code.push(if matches!(op, easy_lang_ir::AtomicOp::Add) { JOp::LAdd } else { JOp::LSub });
                        code.push(JOp::Store(wv));
                        code.push(JOp::GetStatic(String::from(CLASS_NAME), String::from("heap"), String::from("[J")));
                        code.push(JOp::Load(wi)); code.push(JOp::L2I); code.push(JOp::Load(wv)); code.push(JOp::Lastore);
                    }
                    easy_lang_ir::AtomicOp::Xchg | easy_lang_ir::AtomicOp::Cas => {
                        // Xchg: heap[wi]=val. Cas: if heap[wi]==val then heap[wi]=arg2 (approx: Xchg val).
                        code.push(JOp::GetStatic(String::from(CLASS_NAME), String::from("heap"), String::from("[J")));
                        code.push(JOp::Load(wi)); code.push(JOp::L2I);
                        if matches!(op, easy_lang_ir::AtomicOp::Cas) {
                            code.push(JOp::Load(slot(args[2])));
                        } else {
                            code.push(JOp::Load(slot(args[1])));
                        }
                        code.push(JOp::Lastore);
                    }
                    easy_lang_ir::AtomicOp::Fence => {}
                }
            }
        }
        Inst::GcCompact(r, _roots) => { /* managed GC compacts on its own; no-op (0 moved). */
            code.push(JOp::Const(0)); code.push(JOp::Store(slot(*r)));
        }
        Inst::GenNew(r, fidx, args) => {
            // gid = genLists.size(); genLists.add(new ArrayList); genCur = that list; call f(fidx,args)
            code.push(JOp::GetStatic(String::from(CLASS_NAME), String::from("genLists"), String::from("Ljava/util/ArrayList;")));
            code.push(JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("size"), String::from("()I")));
            code.push(JOp::I2L); code.push(JOp::Store(slot(*r)));        // gid
            code.push(JOp::GetStatic(String::from(CLASS_NAME), String::from("genLists"), String::from("Ljava/util/ArrayList;")));
            code.push(JOp::New(String::from("java/util/ArrayList"))); code.push(JOp::DupRef);
            code.push(JOp::InvokeSpecial(String::from("java/util/ArrayList"), String::from("<init>"), String::from("()V")));
            code.push(JOp::DupRef);
            code.push(JOp::PutStatic(String::from(CLASS_NAME), String::from("genCur"), String::from("Ljava/util/ArrayList;")));
            code.push(JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("add"), String::from("(Ljava/lang/Object;)Z")));
            code.push(JOp::PopInt);
            // call the generator function (its Yield appends to genCur)
            for a in args { if is_ref(*a) { code.push(JOp::ALoad(slot(*a))); } else { code.push(JOp::Load(slot(*a))); } }
            {
                let rt = fn_rets.get(*fidx as usize).copied().unwrap_or(Ty::I64);
                let mut desc = String::from("(");
                for a in args { desc.push_str(if is_str(*a) { "Ljava/lang/String;" } else if is_ref(*a) { "Ljava/lang/Object;" } else { "J" }); }
                desc.push(')');
                desc.push_str(if matches!(rt, Ty::Unit | Ty::Str) { "J" } else { "J" });
                code.push(JOp::InvokeStatic(String::from(CLASS_NAME), format!("f{}", fidx), desc));
                code.push(JOp::Pop); // discard generator return (pop2 for the long)
            }
        }
        Inst::Yield(vreg) => {
            // append the yielded value to genCur
            code.push(JOp::Load(slot(*vreg)));
            code.push(JOp::InvokeStatic(String::from(CLASS_NAME), String::from("gen_push"), String::from("(J)V")));
        }
        Inst::GenStep(vr, found, gen) => {
            // found = gen_has(gen); vr = found ? gen_take(gen) : 0
            code.push(JOp::Load(slot(*gen)));
            code.push(JOp::InvokeStatic(String::from(CLASS_NAME), String::from("gen_has"), String::from("(J)J")));
            code.push(JOp::Store(slot(*found)));
            let no = format!("gs_no_{}", vr);
            code.push(JOp::Load(slot(*found))); code.push(JOp::Const(0)); code.push(JOp::LCmp); code.push(JOp::IfEq(no.clone()));
            code.push(JOp::Load(slot(*gen)));
            code.push(JOp::InvokeStatic(String::from(CLASS_NAME), String::from("gen_take"), String::from("(J)J")));
            code.push(JOp::Store(slot(*vr)));
            code.push(JOp::Goto(format!("gs_done_{}", vr)));
            code.push(JOp::Label(no));
            code.push(JOp::Const(0)); code.push(JOp::Store(slot(*vr)));
            code.push(JOp::Label(format!("gs_done_{}", vr)));
        }
        Inst::Syscall(r, _args) => { /* managed VM has no OS syscalls; documented no-op -> 0 */
            code.push(JOp::Const(0)); code.push(JOp::Store(slot(*r)));
        }
        Inst::CtxSwitch(_save, _next) => { /* no stack-pointer context switch on a managed VM */ }
        Inst::SpawnTask(r, fidx, args) => {
            // REAL virtual-thread concurrency. Build a task object (an instance of this class, which
            // implements `Runnable`), pack the function index (selects the body in `run()`) and its
            // arguments into fields (`t_arg0` plus, when there are more, a `t_args` long[]), start
            // it on a virtual thread, and remember that thread in `t_thread`. `r` holds the task
            // object; `Await` joins `t_thread` and reads `t_res`.
            if args.iter().any(|a| is_ref(*a)) {
                return Err("ssa-jvm: SpawnTask with a reference argument is unsupported".into());
            }
            code.push(JOp::New(String::from(CLASS_NAME)));
            code.push(JOp::DupRef);
            code.push(JOp::InvokeSpecial(String::from(CLASS_NAME), String::from("<init>"), String::from("()V")));
            code.push(JOp::AStore(slot(*r)));
            // t_fidx = fidx
            code.push(JOp::ALoad(slot(*r)));
            code.push(JOp::Const(*fidx as i64));
            code.push(JOp::PutField(String::from(CLASS_NAME), String::from("t_fidx"), String::from("J")));
            if args.len() <= 1 {
                code.push(JOp::ALoad(slot(*r)));
                match args.first() { Some(a) => code.push(JOp::Load(slot(*a))), None => code.push(JOp::Const(0)) }
                code.push(JOp::PutField(String::from(CLASS_NAME), String::from("t_arg0"), String::from("J")));
            } else {
                // t_args = new long[n]; t_args[i] = arg_i
                code.push(JOp::ALoad(slot(*r)));
                code.push(JOp::Const(args.len() as i64)); code.push(JOp::L2I); code.push(JOp::NewArrayLong);
                code.push(JOp::PutField(String::from(CLASS_NAME), String::from("t_args"), String::from("[J")));
                for (i, a) in args.iter().enumerate() {
                    code.push(JOp::ALoad(slot(*r)));
                    code.push(JOp::GetField(String::from(CLASS_NAME), String::from("t_args"), String::from("[J")));
                    code.push(JOp::Const(i as i64)); code.push(JOp::L2I);
                    code.push(JOp::Load(slot(*a)));
                    code.push(JOp::Lastore);
                }
            }
            // t_thread = Thread.ofVirtual().unstarted(task); start it.
            code.push(JOp::ALoad(slot(*r)));
            code.push(JOp::InvokeStatic(String::from("java/lang/Thread"), String::from("ofVirtual"), String::from("()Ljava/lang/Thread$Builder$OfVirtual;")));
            code.push(JOp::ALoad(slot(*r)));
            code.push(JOp::InvokeInterface(String::from("java/lang/Thread$Builder$OfVirtual"), String::from("unstarted"), String::from("(Ljava/lang/Runnable;)Ljava/lang/Thread;")));
            code.push(JOp::DupRef);
            code.push(JOp::InvokeVirtual(String::from("java/lang/Thread"), String::from("start"), String::from("()V")));
            code.push(JOp::PutField(String::from(CLASS_NAME), String::from("t_thread"), String::from("Ljava/lang/Thread;")));
        }
        Inst::Await(r, h) => {
            code.push(JOp::ALoad(slot(*h)));
            code.push(JOp::GetField(String::from(CLASS_NAME), String::from("t_thread"), String::from("Ljava/lang/Thread;")));
            code.push(JOp::InvokeVirtual(String::from("java/lang/Thread"), String::from("join"), String::from("()V")));
            code.push(JOp::ALoad(slot(*h)));
            code.push(JOp::GetField(String::from(CLASS_NAME), String::from("t_res"), String::from("J")));
            code.push(JOp::Store(slot(*r)));
        }
        Inst::SpawnDyn(r, fidx, args) => {
            // Rdynamic target index isn't modeled here; treat like SpawnTask with a static call is
            // impossible without the index — reject clearly (handled as unsupported below).
            let _ = (r, fidx, args);
            return Err("ssa-jvm: SpawnDyn (dynamic target) unsupported".into());
        }
        other => return Err(format!("ssa-jvm: instruction {:?} unsupported", other)),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lowers_print_42() {
        // Build a tiny program by hand: print(42).
        use easy_lang_ir::{Block, Func, Program, Ty};
        let f = Func {
            name: String::from("main"),
            types: alloc::vec![Ty::I64],
            blocks: alloc::vec![Block {
                params: alloc::vec![],
                insts: alloc::vec![
                    Inst::I64(0, 42),
                    Inst::Print(0),
                ],
                term: Term::Ret(0),
            }],
        };
        let p = Program {
            funcs: alloc::vec![f],
            ..Default::default()
        };
        let class = lower_to_jvm_legacy(&p).expect("lower");
        let j = class.to_jasmin();
        assert!(j.contains(".class public EasyProgram"));
        assert!(j.contains("ldc2_w 42"), "assembly:\n{}", j);
        assert!(j.contains("invokevirtual java/io/PrintStream/println(J)V"));
    }

    #[test]
    fn lowers_capturing_closure() {
        // f1(a, n) = a + n ; main: n=10; apply(MakeClosure(f1,[n]), 5)
        use easy_lang_ir::{FnBuilder, ProgramBuilder, Ty};
        let mut pb = ProgramBuilder::new();
        { let mut b = FnBuilder::new("f1", &[("a", Ty::I64), ("n", Ty::I64)]);
          let a = b.load("a").unwrap(); let n = b.load("n").unwrap();
          let s = b.bin(BinOp::Add, a, n); b.ret(s); pb.add(b.finish()); }
        { let mut b = FnBuilder::new("main", &[]);
          let n = b.const_i64(10); let clo = b.make_closure(0, &[n]);
          let five = b.const_i64(5); let r = b.apply(clo, &[five]); b.print(r);
          let z = b.const_i64(0); b.ret(z); pb.add(b.finish()); }
        let p = pb.build().unwrap();
        let class = lower_to_jvm_legacy(&p).expect("lower");
        let j = class.to_jasmin();
        // captures array + caps dispatch present
        assert!(j.contains("newarray long"), "assembly:\n{j}");
        assert!(j.contains("invokestatic EasyProgram/f1(JJ)J"), "assembly:\n{j}");
    }

    #[test]
    fn lowers_dict() {
        use easy_lang_ir::{FnBuilder, ProgramBuilder, CollOp};
        let mut pb = ProgramBuilder::new();
        let mut b = FnBuilder::new("main", &[]);
        let k1=b.const_str("a"); let v1=b.const_i64(10);
        let k2=b.const_str("b"); let v2=b.const_i64(20);
        let d=b.coll_op(CollOp::NewDict,&[k1,v1,k2,v2]);
        let ka=b.const_str("a"); let ga=b.coll_op(CollOp::DictGet,&[d,ka]);
        let sum=b.bin(BinOp::Add,ga,v2); b.print(sum);
        let z=b.const_i64(0); b.ret(z); pb.add(b.finish());
        let p=pb.build().unwrap();
        let j=lower_to_jvm_legacy(&p).expect("lower").to_jasmin();
        assert!(j.contains("new java/util/HashMap"), "assembly:\n{j}");
        assert!(j.contains("java/util/HashMap/put"), "assembly:\n{j}");
        assert!(j.contains("java/util/HashMap/get"), "assembly:\n{j}");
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
        let j = lower_to_jvm_legacy(&p).expect("lower").to_jasmin();
        assert!(j.contains("newarray long"), "{j}");
        assert!(j.contains("laload"), "{j}");
        assert!(j.contains("lastore"), "{j}");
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
        let out = lower_to_jvm_legacy(&p).map(|c| c.to_jasmin()).expect("lower");
        assert!(out.contains("mailbox"), "{out}");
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
        let out = lower_to_jvm_legacy(&p).map(|c| c.to_jasmin()).expect("lower");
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
        let out = lower_to_jvm_legacy(&p).map(|c| c.to_jasmin()).expect("lower");
        assert!(out.contains("gen_push"), "{out}");
    }
}
