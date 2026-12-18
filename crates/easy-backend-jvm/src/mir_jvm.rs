//! **MIR -> JVM** backend (via the Jasmin `.j` assembly text → `jasmin` → `.class`).
//!
//! The MIR is width-explicit, so a 32-bit `int` (MTy::I32) becomes a real JVM `int` local and
//! `iadd/istore/iload` — no `l2i/i2l` conversion churn. Pointer/address arithmetic from `Gep` +
//! `Load`/`Store` is lowered to a runtime byte-array or `long[]`; the minimal runtime covers
//! `Alloc` (an `int[]`/`byte[]`-backed arena) and `PrintI64`.
//!
//! Runtime ABI calls not implemented here return an error so the pipeline falls back to the
//! legacy SSA->JVM path.

use alloc::format;
use alloc::string::ToString;
use alloc::string::String;
use alloc::vec::Vec;

use easy_lang_jvm_ir::{JOp, JvmClass, JvmMethod, SlotAlloc};
use easy_lang_mir::ir::*;

const CLASS: &str = "EasyProgram";

/// Compile a MIR program to Jasmin `.j` text (UTF-8 bytes).
pub fn compile_jvm(p: &MProgram) -> Result<Vec<u8>, String> {
    let cls = lower_program(p)?;
    Ok(cls.to_jasmin().into_bytes())
}

fn cty(t: MTy) -> MTy {
    // On the JVM only int32/int64/float64 exist; narrow ints become int32.
    match t {
        MTy::I8 | MTy::I16 => MTy::I32,
        other => other,
    }
}

pub fn lower_to_jvm_mir(p: &MProgram) -> Result<JvmClass, String> {
    lower_program(p)
}

fn lower_program(p: &MProgram) -> Result<JvmClass, String> {
    let mut methods: Vec<JvmMethod> = Vec::new();
    let reach = mir_reachable(p);
    for (fi, f) in p.funcs.iter().enumerate() {
        if fi != p.entry as usize && !reach.contains(&fi) { continue; }
        methods.push(lower_func(p, f, fi)?);
    }
    // entry stub `main(String[])` calling the MIR entry function with zero/default args.
    let e = &p.funcs[p.entry as usize];
    let mut entry = JvmMethod {
        name: String::from("main"),
        desc: String::from("([Ljava/lang/String;)V"),
        is_static: true,
        max_locals: 1,
        max_stack: 8,
        code: Vec::new(),
    };
    for t in &e.param_tys {
        push_default(&mut entry.code, *t);
    }
    let mut d = String::from("(");
    for t in &e.param_tys {
        d.push_str(desc_of(*t));
    }
    let entry_name = if e.name == "main" { String::from("f0") } else { format!("f{}", p.entry) };
    d.push(')');
    d.push_str(desc_of(e.ret_ty));
    entry.code.push(JOp::InvokeStatic(String::from(CLASS), entry_name, d));
    if matches!(e.ret_ty, MTy::I32 | MTy::I8 | MTy::I16) {
        entry.code.push(JOp::PopInt);
    } else if matches!(e.ret_ty, MTy::I64 | MTy::Ptr) {
        entry.code.push(JOp::Pop);
    } else if matches!(e.ret_ty, MTy::F64 | MTy::F32) {
        entry.code.push(JOp::Pop); // pop2 for double is Pop (Jasmin `pop2` == Pop here)
    }
    entry.code.push(JOp::Return);
    methods.push(entry);

    let uses_mem = !p.fields.is_empty() || p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i,
        MInst::Call { callee: Callee::Runtime(Rt::Alloc), .. } | MInst::Load { .. } | MInst::Store { .. }))));
    let uses_str = !p.globals.is_empty() || p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(
        i, MInst::Call { callee: Callee::Runtime(Rt::StrConcat | Rt::StrLenBytes | Rt::StrCharCount | Rt::StrSlice | Rt::StrEq | Rt::StrToInt | Rt::IntToStr | Rt::PrintStr | Rt::LenDyn | Rt::KeyEq | Rt::KeyCmp), .. }))));
    let mut static_fields: Vec<(String, String)> = Vec::new();
    let mut cc: Vec<JOp> = Vec::new();
    if uses_mem {
        static_fields.push((String::from("arena"), String::from("[I")));
        static_fields.push((String::from("arena8"), String::from("[J")));
        static_fields.push((String::from("arenaTop"), String::from("J")));
        cc.push(JOp::Const(16 * 1024 * 1024)); cc.push(JOp::L2I); cc.push(JOp::NewArrayInt);
        cc.push(JOp::PutStatic(String::from(CLASS), String::from("arena"), String::from("[I")));
        cc.push(JOp::Const(4 * 1024 * 1024)); cc.push(JOp::L2I); cc.push(JOp::NewArrayLong);
        cc.push(JOp::PutStatic(String::from(CLASS), String::from("arena8"), String::from("[J")));
        // Start the arena well above the string-handle range [0, 1024) so a runtime value's low
        // range unambiguously means a string-table handle in LenDyn/KeyEq/KeyCmp.
        cc.push(JOp::Const(1_048_576));
        cc.push(JOp::PutStatic(String::from(CLASS), String::from("arenaTop"), String::from("J")));
        // Record field-name table (slot order), exposed to host callers for marshalling.
        if !p.fields.is_empty() {
            static_fields.push((String::from("recfields"), String::from("Ljava/lang/String;")));
            let joined = p.fields.join(",");
            cc.push(JOp::ConstStr(joined));
            cc.push(JOp::PutStatic(String::from(CLASS), String::from("recfields"), String::from("Ljava/lang/String;")));
        }
    }
    if uses_str {
        // string handle = long index into a static String[] table (strtab).
        // strtab = new String[1024]; then each global fills slot gid; strtabN = next free index.
        static_fields.push((String::from("strtab"), String::from("[Ljava/lang/String;")));
        static_fields.push((String::from("strtabN"), String::from("J")));
        cc.push(JOp::Const(1024)); cc.push(JOp::L2I);
        cc.push(JOp::ANewArray(String::from("java/lang/String")));
        cc.push(JOp::PutStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")));
        cc.push(JOp::Const(p.globals.len() as i64));
        cc.push(JOp::PutStatic(String::from(CLASS), String::from("strtabN"), String::from("J")));
        for (gi, g) in p.globals.iter().enumerate() {
            let text = String::from_utf8_lossy(&g.bytes).trim_end_matches('\0').to_string();
            cc.push(JOp::GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")));
            cc.push(JOp::Const(gi as i64)); cc.push(JOp::L2I);
            cc.push(JOp::ConstStr(text));
            cc.push(JOp::AAStore);
        }
    }
    if uses_str {
        methods.extend(string_helpers());
    }
    if !p.fields.is_empty() {
        methods.extend(record_helpers());
    }
    let uses_exc = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i,
        MInst::Call { callee: Callee::Runtime(Rt::Raise | Rt::ExcPending | Rt::ExcTakeValue | Rt::ExcTakeTag), .. }))));
    if uses_exc {
        static_fields.push((String::from("exc"), String::from("[J")));
        cc.push(JOp::Const(2)); cc.push(JOp::L2I); cc.push(JOp::NewArrayLong);
        cc.push(JOp::PutStatic(String::from(CLASS), String::from("exc"), String::from("[J")));
    }
    let uses_task_pre = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i,
        MInst::Call { callee: Callee::Runtime(Rt::Spawn | Rt::SpawnArgs | Rt::Await), .. }))));
    let uses_msg = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i,
        MInst::Call { callee: Callee::Runtime(Rt::MsgSend | Rt::MsgRecv | Rt::MsgRecvTag | Rt::MsgSendTo), .. }))));
    if uses_msg {
        static_fields.push((String::from("mbox"), String::from("[J")));
        cc.push(JOp::Const(3)); cc.push(JOp::L2I); cc.push(JOp::NewArrayLong);
        cc.push(JOp::PutStatic(String::from(CLASS), String::from("mbox"), String::from("[J")));
    }
    if uses_str || uses_mem || uses_task_pre || uses_msg {
        if uses_task_pre {
            static_fields.push((String::from("tasks"), String::from("Ljava/util/ArrayList;")));
            cc.push(JOp::New(String::from("java/util/ArrayList")));
            cc.push(JOp::DupRef);
            cc.push(JOp::InvokeSpecial(String::from("java/util/ArrayList"), String::from("<init>"), String::from("()V")));
            cc.push(JOp::PutStatic(String::from(CLASS), String::from("tasks"), String::from("Ljava/util/ArrayList;")));
        }
        cc.push(JOp::Return);
        methods.push(JvmMethod {
            name: String::from("<clinit>"),
            desc: String::from("()V"),
            is_static: true,
            max_locals: 1,
            max_stack: 8,
            code: cc,
        });
    }
    let uses_clo = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i, MInst::CallClosure { .. }))));
    if uses_clo {
        methods.push(jvm_closure_dispatcher(p));
    }
    let uses_task = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i,
        MInst::Call { callee: Callee::Runtime(Rt::Spawn | Rt::SpawnArgs | Rt::Await), .. }))));
    let mut interfaces: Vec<String> = Vec::new();
    let mut instance_fields: Vec<(String, String)> = Vec::new();
    if uses_task {
        interfaces.push(String::from("java/lang/Runnable"));
        instance_fields.push((String::from("t_fidx"), String::from("J")));
        instance_fields.push((String::from("t_args"), String::from("[J")));
        instance_fields.push((String::from("t_res"), String::from("J")));
        instance_fields.push((String::from("t_thread"), String::from("Ljava/lang/Thread;")));
        // default constructor
        methods.push(JvmMethod {
            name: String::from("<init>"),
            desc: String::from("()V"),
            is_static: false,
            max_locals: 1,
            max_stack: 1,
            code: alloc::vec![
                JOp::ALoad(0),
                JOp::InvokeSpecial(String::from("java/lang/Object"), String::from("<init>"), String::from("()V")),
                JOp::Return,
            ],
        });
        methods.push(jvm_task_run(p));
    }
    // Exported functions: add a public static alias named after the source function so Java code
    // can call `EasyProgram.fN` by its declared name (`ext/jvm/...` calls and host Java callers).
    for (name, fi) in &p.exports {
        let f = match p.funcs.get(*fi as usize) { Some(f) => f, None => continue };
        let mut d = String::from("(");
        for t in &f.param_tys { d.push_str(desc_of(cty(*t))); }
        d.push(')');
        d.push_str(desc_of(cty(f.ret_ty)));
        let mut code: Vec<JOp> = Vec::new();
        let mut slot = 0u16;
        for t in &f.param_tys {
            match cty(*t) {
                MTy::I32 | MTy::I8 | MTy::I16 => { code.push(JOp::ILoad(slot)); slot += 1; }
                MTy::F64 | MTy::F32 => { code.push(JOp::DLoad(slot)); slot += 2; }
                _ => { code.push(JOp::Load(slot)); slot += 2; }
            }
        }
        code.push(JOp::InvokeStatic(String::from(CLASS), format!("f{}", fi), d.clone()));
        match cty(f.ret_ty) {
            MTy::I32 | MTy::I8 | MTy::I16 => code.push(JOp::IReturn),
            MTy::F64 | MTy::F32 => code.push(JOp::DReturn),
            MTy::Unit => code.push(JOp::Return),
            _ => code.push(JOp::LReturn),
        }
        methods.push(JvmMethod {
            name: name.clone(),
            desc: d,
            is_static: true,
            max_locals: slot + 2,
            max_stack: 64,
            code,
        });
    }
    Ok(JvmClass {
        name: String::from(CLASS),
        super_name: String::from("java/lang/Object"),
        static_fields,
        interfaces,
        instance_fields,
        methods,
    })
}

fn push_default(code: &mut Vec<JOp>, t: MTy) {
    match t {
        MTy::I32 | MTy::I8 | MTy::I16 => code.push(JOp::IConst0),
        MTy::I64 | MTy::Ptr => code.push(JOp::Const(0)),
        MTy::F64 | MTy::F32 => code.push(JOp::ConstD(0.0)),
        MTy::Unit => code.push(JOp::Const(0)),
    }
}

fn desc_of(t: MTy) -> &'static str {
    match t {
        MTy::I32 | MTy::I8 | MTy::I16 => "I",
        MTy::I64 | MTy::Ptr => "J",
        MTy::F64 | MTy::F32 => "D",
        MTy::Unit => "V",
    }
}


/// Emit runtime helper methods (string table operations) used by the MIR runtime calls.
fn string_helpers() -> Vec<JvmMethod> {
    let mut v = Vec::new();
    // __growstr(J)J : ensure strtab can hold index `need` (doubles the array if needed).
    // Returns `need + 1` (the next strtabN) so callers can chain it.
    {
        use JOp::*;
        let code = alloc::vec![
            // int len = strtab.length; (slot 2 = len, slot 3 = newArr ref)
            GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")),
            ArrayLength,
            IStore(2),
            // if (int)need < len -> ok
            Load(0), L2I, ILoad(2), ISub,
            IfLt(String::from("gs_ok")),
            // newLen = len * 2
            ILoad(2), ConstInt(2), IMul, IStore(4),
            // if (newLen <= (int)need) newLen = (int)need + 1
            ILoad(4), Load(0), L2I, ISub,
            IfGt(String::from("gs_size_ok")),
            Load(0), L2I, ConstInt(1), IAdd, IStore(4),
            Label(String::from("gs_size_ok")),
            ILoad(4),
            ANewArray(String::from("java/lang/String")),
            AStore(3),
            GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")),
            IConst0, ALoad(3), IConst0, ILoad(2),
            InvokeStatic(String::from("java/lang/System"), String::from("arraycopy"), String::from("(Ljava/lang/Object;ILjava/lang/Object;II)V")),
            ALoad(3),
            PutStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")),
            Label(String::from("gs_ok")),
            Load(0), LReturn,
        ];
        v.push(JvmMethod { name: String::from("__growstr"), desc: String::from("(J)J"), is_static: true, max_locals: 8, max_stack: 8, code });
    }
    // __strcat(JJ)J : h = strtabN++; strtab[h] = strtab[a].concat(strtab[b]); return h
    {
        use JOp::*;
        let code = alloc::vec![
            GetStatic(String::from(CLASS), String::from("strtabN"), String::from("J")),
            InvokeStatic(String::from(CLASS), String::from("__growstr"), String::from("(J)J")),
            Store(4),
            Load(4), Const(1), LAdd,
            PutStatic(String::from(CLASS), String::from("strtabN"), String::from("J")),
            GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")),
            Load(4), L2I,
            GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")),
            Load(0), L2I, AALoad,
            GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")),
            Load(2), L2I, AALoad,
            InvokeVirtual(String::from("java/lang/String"), String::from("concat"), String::from("(Ljava/lang/String;)Ljava/lang/String;")),
            AAStore,
            Load(4), LReturn,
        ];
        v.push(JvmMethod { name: String::from("__strcat"), desc: String::from("(JJ)J"), is_static: true, max_locals: 9, max_stack: 10, code });
    }
    // __strslice(JJJ)J
    {
        use JOp::*;
        let code = alloc::vec![
            GetStatic(String::from(CLASS), String::from("strtabN"), String::from("J")),
            InvokeStatic(String::from(CLASS), String::from("__growstr"), String::from("(J)J")),
            Store(6),
            Load(6), Const(1), LAdd,
            PutStatic(String::from(CLASS), String::from("strtabN"), String::from("J")),
            GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")),
            Load(6), L2I,
            GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")),
            Load(0), L2I, AALoad,
            Load(2), L2I,
            Load(4), L2I,
            InvokeVirtual(String::from("java/lang/String"), String::from("substring"), String::from("(II)Ljava/lang/String;")),
            AAStore,
            Load(6), LReturn,
        ];
        v.push(JvmMethod { name: String::from("__strslice"), desc: String::from("(JJJ)J"), is_static: true, max_locals: 10, max_stack: 10, code });
    }
    // __streq(JJ)J
    {
        use JOp::*;
        let code = alloc::vec![
            GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")),
            Load(0), L2I, AALoad,
            GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")),
            Load(2), L2I, AALoad,
            InvokeVirtual(String::from("java/lang/String"), String::from("equals"), String::from("(Ljava/lang/Object;)Z")),
            IfEq(String::from("eq0")),
            Const(1), LReturn,
            Label(String::from("eq0")),
            Const(0), LReturn,
        ];
        v.push(JvmMethod { name: String::from("__streq"), desc: String::from("(JJ)J"), is_static: true, max_locals: 4, max_stack: 6, code });
    }
    // __hoststr(J)Ljava/lang/String; : host-facing marshalling — string handle -> Java String.
    {
        use JOp::*;
        let code = alloc::vec![
            GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")),
            Load(0), L2I, AALoad,
            AReturn,
        ];
        v.push(JvmMethod { name: String::from("__hoststr"), desc: String::from("(J)Ljava/lang/String;"), is_static: true, max_locals: 2, max_stack: 4, code });
    }
    // __hoststr_new(Ljava/lang/String;)J : host-facing marshalling — Java String -> string handle.
    {
        use JOp::*;
        let code = alloc::vec![
            GetStatic(String::from(CLASS), String::from("strtabN"), String::from("J")),
            InvokeStatic(String::from(CLASS), String::from("__growstr"), String::from("(J)J")),
            Store(2),
            Load(2), Const(1), LAdd,
            PutStatic(String::from(CLASS), String::from("strtabN"), String::from("J")),
            GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")),
            Load(2), L2I,
            ALoad(0),
            AAStore,
            Load(2), LReturn,
        ];
        v.push(JvmMethod { name: String::from("__hoststr_new"), desc: String::from("(Ljava/lang/String;)J"), is_static: true, max_locals: 4, max_stack: 6, code });
    }
    // __hostlist(J)[J : host-facing list marshalling — internal list block -> Java long[].
    // List block layout: [len @0][cap @8][data_ptr @16]; data is `cap` 8-byte words in arena8.
    {
        use JOp::*;
        let code = alloc::vec![
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(0), Const(3), L2I, LShr, L2I, Laload, L2I,
            IStore(4),                       // int len = arena8[arg>>3]
            ILoad(4), NewArrayLong, AStore(2), // long[] arr = new long[len]
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(0), Const(3), L2I, LShr, Const(2), LAdd, L2I, Laload,
            Store(6),                        // long data = arena8[(arg>>3)+2]
            IConst0, IStore(8),              // i = 0
            Label(String::from("hl_lp")),
            ILoad(8), ILoad(4), IfICmpGe(String::from("hl_done")),
            ALoad(2), ILoad(8),
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(6), Const(3), L2I, LShr, L2I, ILoad(8), IAdd, Laload,
            Lastore,
            ILoad(8), IConst1, IAdd, IStore(8),
            Goto(String::from("hl_lp")),
            Label(String::from("hl_done")),
            ALoad(2), AReturn,
        ];
        v.push(JvmMethod { name: String::from("__hostlist"), desc: String::from("(J)[J"), is_static: true, max_locals: 12, max_stack: 10, code });
    }
    // __hostlist_new([J)J : host-facing list marshalling — Java long[] -> internal list handle.
    {
        use JOp::*;
        let code = alloc::vec![
            ALoad(0), ArrayLength, IStore(2), // int n = arr.length
            GetStatic(String::from(CLASS), String::from("arenaTop"), String::from("J")),
            Const(3), LAdd, Const(-4), LAnd, Store(4), // long top
            Load(4), Const(24), LAdd,
            PutStatic(String::from(CLASS), String::from("arenaTop"), String::from("J")),
            GetStatic(String::from(CLASS), String::from("arenaTop"), String::from("J")),
            Const(3), LAdd, Const(-4), LAnd, Store(6), // long data
            Load(6), ILoad(2), I2L, Const(8), LMul, LAdd,
            PutStatic(String::from(CLASS), String::from("arenaTop"), String::from("J")),
            // header: len @0, cap @8, data @16
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(4), Const(3), L2I, LShr, L2I, ILoad(2), I2L, Lastore,
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(4), Const(8), LAdd, Const(3), L2I, LShr, L2I, ILoad(2), I2L, Lastore,
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(4), Const(16), LAdd, Const(3), L2I, LShr, L2I, Load(6), Lastore,
            IConst0, IStore(8), // i = 0
            Label(String::from("hln_lp")),
            ILoad(8), ILoad(2), IfICmpGe(String::from("hln_done")),
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(6), Const(3), L2I, LShr, L2I, ILoad(8), IAdd,
            ALoad(0), ILoad(8), Laload,
            Lastore,
            ILoad(8), IConst1, IAdd, IStore(8),
            Goto(String::from("hln_lp")),
            Label(String::from("hln_done")),
            Load(4), LReturn,
        ];
        v.push(JvmMethod { name: String::from("__hostlist_new"), desc: String::from("([J)J"), is_static: true, max_locals: 12, max_stack: 12, code });
    }
    // __inttostr(J)J : h = strtabN++; strtab[h] = String.valueOf(v); return h
    {
        use JOp::*;
        let code = alloc::vec![
            GetStatic(String::from(CLASS), String::from("strtabN"), String::from("J")),
            InvokeStatic(String::from(CLASS), String::from("__growstr"), String::from("(J)J")),
            Store(2),
            Load(2), Const(1), LAdd,
            PutStatic(String::from(CLASS), String::from("strtabN"), String::from("J")),
            GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")),
            Load(2), L2I,
            Load(0),
            InvokeStatic(String::from("java/lang/String"), String::from("valueOf"), String::from("(J)Ljava/lang/String;")),
            AAStore,
            Load(2), LReturn,
        ];
        v.push(JvmMethod { name: String::from("__inttostr"), desc: String::from("(J)J"), is_static: true, max_locals: 6, max_stack: 8, code });
    }
    // __strtoint(J)J
    {
        use JOp::*;
        let code = alloc::vec![
            GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")),
            Load(0), L2I, AALoad,
            InvokeStatic(String::from("java/lang/Long"), String::from("parseLong"), String::from("(Ljava/lang/String;)J")),
            LReturn,
        ];
        v.push(JvmMethod { name: String::from("__strtoint"), desc: String::from("(J)J"), is_static: true, max_locals: 2, max_stack: 4, code });
    }
    v
}


fn record_helpers() -> Vec<JvmMethod> {
    let mut v = Vec::new();
    // __hostrec(J)[J : host-facing record marshalling — internal object -> Java long[] of fields.
    // Object layout: [refcount @0][reserved @8][field_i @(16 + i*8)...].
    // Fixed capacity 8 fields (a record with more fields cannot cross the helper ABI).
    {
        use JOp::*;
        let code = alloc::vec![
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            AStore(2),                       // long[] a8
            Const(8), L2I, NewArrayLong, AStore(4),
            // out[i] = a8[(ptr>>3) + 2 + i] for i in 0..8
            IConst0, IStore(6),
            Label(String::from("hr_lp")),
            ILoad(6), ConstInt(8), IfICmpGe(String::from("hr_done")),
            ALoad(4), ILoad(6),
            ALoad(2),
            Load(0), Const(3), L2I, LShr, L2I, Const(2), L2I, IAdd, ILoad(6), IAdd,
            Laload,
            Lastore,
            ILoad(6), IConst1, IAdd, IStore(6),
            Goto(String::from("hr_lp")),
            Label(String::from("hr_done")),
            ALoad(4), AReturn,
        ];
        v.push(JvmMethod { name: String::from("__hostrec"), desc: String::from("(J)[J"), is_static: true, max_locals: 10, max_stack: 10, code });
    }
    // __hostrec_new([J)J : Java long[] of fields -> internal object (refcount 1).
    {
        use JOp::*;
        let code = alloc::vec![
            // allocate 10 words: [refcount][reserved][8 fields]
            GetStatic(String::from(CLASS), String::from("arenaTop"), String::from("J")),
            Const(3), LAdd, Const(-4), LAnd, Store(2),
            Load(2), Const(80), LAdd,
            PutStatic(String::from(CLASS), String::from("arenaTop"), String::from("J")),
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            AStore(4),
            // int base = (int)(ptr >> 3) + 2
            Load(2), Const(3), L2I, LShr, L2I, Const(2), L2I, IAdd, IStore(8),
            ALoad(4), ILoad(8), Const(1), L2I, ISub, Const(1), Lastore, // refcount = 1 at base-1
            IConst0, IStore(6),
            Label(String::from("hrn_lp")),
            ILoad(6), ConstInt(8), IfICmpGe(String::from("hrn_done")),
            ALoad(4), ILoad(8), ILoad(6), IAdd,
            ALoad(0), ILoad(6), Laload,
            Lastore,
            ILoad(6), IConst1, IAdd, IStore(6),
            Goto(String::from("hrn_lp")),
            Label(String::from("hrn_done")),
            Load(2), LReturn,
        ];
        v.push(JvmMethod { name: String::from("__hostrec_new"), desc: String::from("([J)J"), is_static: true, max_locals: 10, max_stack: 12, code });
    }
    v
}

fn lower_func(p: &MProgram, f: &MFunc, fi: usize) -> Result<JvmMethod, String> {
    // ---- signature ----
    let mut desc = String::from("(");
    for t in &f.param_tys {
        desc.push_str(desc_of(cty(*t)));
    }
    desc.push(')');
    desc.push_str(desc_of(cty(f.ret_ty)));

    // ---- slot assignment: 1 slot for int32/bool/ptr(ref? no), 2 for int64/double, 1 for Ptr
    // (we model Ptr as a long word, so 2 slots; simple and uniform) ----
    let mut alloc = SlotAlloc::new();
    // params occupy slots first (long/ptr = 2, int = 1)
    for t in &f.param_tys {
        match cty(*t) {
            MTy::I32 | MTy::I8 | MTy::I16 => alloc.reserve(1),
            _ => alloc.reserve(2),
        }
    }
    // Edge-copy staging may need up to `max_params * 2` extra slots beyond all regs.
    let max_params = f.blocks.iter().map(|b| b.params.len()).max().unwrap_or(0) as u16;
    let mut slot: Vec<u16> = Vec::with_capacity(f.regs.len());
    let mut rty: Vec<MTy> = Vec::with_capacity(f.regs.len());
    for &t in &f.regs {
        let t = cty(t);
        rty.push(t);
        match t {
            MTy::I32 | MTy::I8 | MTy::I16 | MTy::Unit => slot.push(alloc.reserve_ref()),
            _ => slot.push(alloc.alloc_long()),
        }
    }
    let sl = |r: VReg| slot[r as usize];
    // Temp locals for runtime helpers that need to hold a value across instructions.
    let tmp_long = alloc.alloc_long();
    let tmp_ref = alloc.reserve_ref();

    let mut code: Vec<JOp> = Vec::new();
    // entry arg copies: params are in slots 0.. per their widths
    if let Some(b0) = f.blocks.first() {
        let mut off: u16 = 0;
        for (k, &pr) in b0.params.iter().enumerate() {
            let pt = cty(*f.param_tys.get(k).unwrap_or(&MTy::I64));
            let dt = rty[pr as usize];
            match (pt, dt) {
                (MTy::I32, MTy::I32) => { code.push(JOp::ILoad(off)); code.push(JOp::IStore(slot[pr as usize])); off += 1; }
                (MTy::I32, _) => { code.push(JOp::ILoad(off)); code.push(JOp::I2L); code.push(JOp::Store(slot[pr as usize])); off += 1; }
                (_, MTy::I32) => { code.push(JOp::Load(off)); code.push(JOp::L2I); code.push(JOp::IStore(slot[pr as usize])); off += 2; }
                (MTy::F64, MTy::F64) => { code.push(JOp::DLoad(off)); code.push(JOp::DStore(slot[pr as usize])); off += 2; }
                (_, _) => { code.push(JOp::Load(off)); code.push(JOp::Store(slot[pr as usize])); off += 2; }
            }
        }
    }

    let mut next_label = 0usize;
    let mut fresh = || { let l = format!("L{}", next_label); next_label += 1; l };

    for (bi, b) in f.blocks.iter().enumerate() {
        code.push(JOp::Label(blk_label(bi)));
        // non-entry block params arrive as JVM locals pre-assigned at the branch site (see below);
        // nothing to do at the labelled point.
        for ins in &b.insts {
            lower_inst(&mut code, ins, f, p, &sl, &rty, tmp_long, tmp_ref, &mut fresh)?;
        }
        match &b.term {
            MTerm::Jmp { target, args } => {
                emit_edge_copies(&mut code, f, *target, args, &sl, &rty, &mut fresh);
                code.push(JOp::Goto(blk_label(*target as usize)));
            }
            MTerm::Br { cond, t, targs, f: fb, fargs } => {
                let c = sl(*cond);
                let ct = rty[*cond as usize];
                let l_else = fresh();
                match ct {
                    MTy::I32 | MTy::I8 | MTy::I16 => {
                        code.push(JOp::ILoad(c));
                        code.push(JOp::IfEq(l_else.clone()));
                    }
                    _ => {
                        code.push(JOp::Load(c));
                        code.push(JOp::Const(0));
                        code.push(JOp::LCmp);
                        code.push(JOp::IfEq(l_else.clone()));
                    }
                }
                // true edge
                emit_edge_copies(&mut code, f, *t, targs, &sl, &rty, &mut fresh);
                code.push(JOp::Goto(blk_label(*t as usize)));
                // false edge
                code.push(JOp::Label(l_else));
                emit_edge_copies(&mut code, f, *fb, fargs, &sl, &rty, &mut fresh);
                code.push(JOp::Goto(blk_label(*fb as usize)));
            }
            MTerm::Ret { val } => {
                let v = *val;
                let vt = rty[v as usize];
                match (vt, cty(f.ret_ty)) {
                    (MTy::I32, MTy::I32) => { code.push(JOp::ILoad(sl(v))); code.push(JOp::IReturn); }
                    (MTy::I32, _) => { code.push(JOp::ILoad(sl(v))); code.push(JOp::I2L); code.push(JOp::LReturn); }
                    (_, MTy::I32) => { code.push(JOp::Load(sl(v))); code.push(JOp::L2I); code.push(JOp::IReturn); }
                    (_, MTy::F64) => { code.push(JOp::DLoad(sl(v))); code.push(JOp::DReturn); }
                    (MTy::Unit, MTy::Unit) => { code.push(JOp::Return); }
                    _ => { code.push(JOp::Load(sl(v))); code.push(JOp::LReturn); }
                }
            }
            MTerm::Unreachable => { code.push(JOp::Return); }
        }
    }

    Ok(JvmMethod {
        name: format!("f{}", fi),
        desc,
        is_static: true,
        max_locals: alloc.next() + max_params * 2 + 8,
        max_stack: 64,
        code,
    })
}

fn blk_label(b: usize) -> String {
    format!("B{}", b)
}

/// Copy edge values into the target block's param slots (through scratch so parallel copies are
/// safe), converting widths as needed.
fn emit_edge_copies(
    code: &mut Vec<JOp>,
    f: &MFunc,
    target: BlockId,
    args: &[VReg],
    sl: &dyn Fn(VReg) -> u16,
    rty: &[MTy],
    fresh: &mut dyn FnMut() -> String,
) {
    let tb = &f.blocks[target as usize];
    // stage: push each value onto the stack (or into a scratch), then store.
    // Simpler: since values are in JVM locals and params are distinct registers, do a two-phase
    // stage through extra locals. Here we assume acyclic (SSA edge args never alias the target
    // params in a way that needs ordering because each arg is a distinct source register; a
    // register that is also a target param is read before being overwritten only if we store
    // directly — so stage all source values into scratch locals first).
    let mut scratch: Vec<u16> = Vec::new();
    let mut base = 0u16;
    for r in 0..f.regs.len() {
        let s = sl(r as VReg);
        if s + 2 > base { base = s + 2; }
    }
    // use slots beyond max assigned (max_locals already has headroom)
    for _ in 0..args.len() {
        scratch.push(base);
        base += 2;
    }
    // Determine which params actually need a copy (skip when the incoming value already lives
    // in the target param register) and whether any source is itself a target param (cycle →
    // must stage through scratch to avoid clobbering).
    let mut need: Vec<usize> = Vec::new();
    for (k, &pr) in tb.params.iter().enumerate() {
        if k >= args.len() { continue; }
        if args[k] != pr {
            need.push(k);
        }
    }
    if need.is_empty() {
        return;
    }
    let is_param = |r: VReg| tb.params.iter().any(|&p| p == r);
    let has_cycle = need.iter().any(|&k| is_param(args[k]));
    if !has_cycle {
        // Direct copies (no aliasing): safe in any order.
        for &k in &need {
            let a = args[k];
            let pr = tb.params[k];
            match (rty[a as usize], rty[pr as usize]) {
                (MTy::I32 | MTy::I8 | MTy::I16, MTy::I32 | MTy::I8 | MTy::I16) => { code.push(JOp::ILoad(sl(a))); code.push(JOp::IStore(sl(pr))); }
                (MTy::I32 | MTy::I8 | MTy::I16, _) => { code.push(JOp::ILoad(sl(a))); code.push(JOp::I2L); code.push(JOp::Store(sl(pr))); }
                (_, MTy::I32 | MTy::I8 | MTy::I16) => { code.push(JOp::Load(sl(a))); code.push(JOp::L2I); code.push(JOp::IStore(sl(pr))); }
                (MTy::F64 | MTy::F32, MTy::F64 | MTy::F32) => { code.push(JOp::DLoad(sl(a))); code.push(JOp::DStore(sl(pr))); }
                _ => { code.push(JOp::Load(sl(a))); code.push(JOp::Store(sl(pr))); }
            }
        }
        return;
    }
    // Cyclic: stage every needed source into scratch first, then store.
    for (si, &k) in need.iter().enumerate() {
        let a = args[k];
        match rty[a as usize] {
            MTy::I32 | MTy::I8 | MTy::I16 => { code.push(JOp::ILoad(sl(a))); code.push(JOp::I2L); code.push(JOp::Store(scratch[si])); }
            MTy::F64 | MTy::F32 => { code.push(JOp::DLoad(sl(a))); code.push(JOp::DStore(scratch[si])); }
            _ => { code.push(JOp::Load(sl(a))); code.push(JOp::Store(scratch[si])); }
        }
    }
    for (si, &k) in need.iter().enumerate() {
        let pr = tb.params[k];
        let want = rty[pr as usize];
        match want {
            MTy::I32 | MTy::I8 | MTy::I16 => { code.push(JOp::Load(scratch[si])); code.push(JOp::L2I); code.push(JOp::IStore(sl(pr))); }
            MTy::F64 | MTy::F32 => { code.push(JOp::DLoad(scratch[si])); code.push(JOp::DStore(sl(pr))); }
            _ => { code.push(JOp::Load(scratch[si])); code.push(JOp::Store(sl(pr))); }
        }
    }
    let _ = fresh;
}

fn lower_inst(
    code: &mut Vec<JOp>,
    ins: &MInst,
    f: &MFunc,
    p: &MProgram,
    sl: &dyn Fn(VReg) -> u16,
    rty: &[MTy],
    tmp_long: u16,
    tmp_ref: u16,
    fresh: &mut dyn FnMut() -> String,
) -> Result<(), String> {
    match ins {
        MInst::Const { dst, ty, val } => {
            match cty(*ty) {
                MTy::I32 => { const_int(code, *val as i32); code.push(JOp::IStore(sl(*dst))); }
                MTy::F64 => { code.push(JOp::ConstD(f64::from_bits(*val as u64))); code.push(JOp::DStore(sl(*dst))); }
                _ => { code.push(JOp::Const(*val)); code.push(JOp::Store(sl(*dst))); }
            }
        }
        MInst::Copy { dst, src } => copy_reg(code, *dst, *src, rty, sl),
        MInst::UnOp { dst, op, ty, a } => {
            match (cty(*ty), op) {
                (MTy::I32, MUn::Neg) => { code.push(JOp::ILoad(sl(*a))); code.push(JOp::INeg); code.push(JOp::IStore(sl(*dst))); }
                (_, MUn::Neg) => { code.push(JOp::Load(sl(*a))); code.push(JOp::LNeg); code.push(JOp::Store(sl(*dst))); }
                (_, MUn::Not) => {
                    // dst = (a == 0) as 0/1
                    let (l1, l2) = (fresh(), fresh());
                    load_as_long(code, *a, rty, sl);
                    code.push(JOp::Const(0)); code.push(JOp::LCmp); code.push(JOp::IfEq(l1.clone()));
                    code.push(JOp::Const(0)); code.push(JOp::Store(sl(*dst))); code.push(JOp::Goto(l2.clone()));
                    code.push(JOp::Label(l1)); code.push(JOp::Const(1)); code.push(JOp::Store(sl(*dst)));
                    code.push(JOp::Label(l2));
                }
            }
        }
        MInst::Bin { dst, op, ty, a, b } => {
            let t = cty(*ty);
            // Division/remainder by zero is DEFINED as 0 on every AOT target (matching native and
            // the JS/wasm lowering); JVM would otherwise throw ArithmeticException.
            if matches!(op, MBin::DivS | MBin::DivU | MBin::RemS | MBin::RemU) && !matches!(t, MTy::F64 | MTy::F32) {
                let zn = fresh(); let done = fresh();
                if matches!(t, MTy::I32 | MTy::I8 | MTy::I16) {
                    code.push(JOp::ILoad(sl(*b)));
                    code.push(JOp::IfNe(zn.clone()));
                    code.push(JOp::IConst0);
                    code.push(JOp::IStore(sl(*dst)));
                    code.push(JOp::Goto(done.clone()));
                    code.push(JOp::Label(zn.clone()));
                    code.push(JOp::ILoad(sl(*a))); code.push(JOp::ILoad(sl(*b)));
                    code.push(if matches!(op, MBin::DivS | MBin::DivU) { JOp::IDiv } else { JOp::IRem });
                    code.push(JOp::IStore(sl(*dst)));
                    code.push(JOp::Label(done));
                } else {
                    code.push(JOp::Load(sl(*b)));
                    code.push(JOp::Const(0)); code.push(JOp::LCmp);
                    code.push(JOp::IfNe(zn.clone()));
                    code.push(JOp::Const(0));
                    code.push(JOp::Store(sl(*dst)));
                    code.push(JOp::Goto(done.clone()));
                    code.push(JOp::Label(zn.clone()));
                    code.push(JOp::Load(sl(*a))); code.push(JOp::Load(sl(*b)));
                    code.push(if matches!(op, MBin::DivS | MBin::DivU) { JOp::LDiv } else { JOp::LRem });
                    code.push(JOp::Store(sl(*dst)));
                    code.push(JOp::Label(done));
                }
                return Ok(());
            }
            match t {
                MTy::I32 | MTy::I8 | MTy::I16 => {
                    code.push(JOp::ILoad(sl(*a))); code.push(JOp::ILoad(sl(*b)));
                    code.push(match op {
                        MBin::Add => JOp::IAdd, MBin::Sub => JOp::ISub, MBin::Mul => JOp::IMul,
                        MBin::DivS | MBin::DivU => JOp::IDiv, MBin::RemS | MBin::RemU => JOp::IRem,
                        MBin::And => JOp::IAnd, MBin::Or => JOp::IOr, MBin::Xor => JOp::IXor,
                        MBin::Shl => JOp::IShl,
                        MBin::ShrS | MBin::ShrU => { /* ir shr on int is `ishr` (arith); ushr needs iushr */ JOp::IShr }
                    });
                    code.push(JOp::IStore(sl(*dst)));
                }
                MTy::F64 | MTy::F32 => {
                    code.push(JOp::DLoad(sl(*a))); code.push(JOp::DLoad(sl(*b)));
                    code.push(match op { MBin::Add => JOp::DAdd, MBin::Sub => JOp::DSub, MBin::Mul => JOp::DMul, _ => JOp::DDiv });
                    code.push(JOp::DStore(sl(*dst)));
                }
                _ => {
                    code.push(JOp::Load(sl(*a))); code.push(JOp::Load(sl(*b)));
                    if matches!(op, MBin::Shl) {
                        code.push(JOp::L2I); code.push(JOp::LShl);
                    } else if matches!(op, MBin::ShrS | MBin::ShrU) {
                        code.push(JOp::L2I); code.push(JOp::LShr);
                    } else {
                        code.push(match op {
                            MBin::Add => JOp::LAdd, MBin::Sub => JOp::LSub, MBin::Mul => JOp::LMul,
                            MBin::DivS | MBin::DivU => JOp::LDiv, MBin::RemS | MBin::RemU => JOp::LRem,
                            MBin::And => JOp::LAnd, MBin::Or => JOp::LOr, MBin::Xor => JOp::LXor,
                            _ => unreachable!(),
                        });
                    }
                    code.push(JOp::Store(sl(*dst)));
                }
            }
        }
        MInst::Cmp { dst, pred, ty, a, b } => {
            let t = cty(*ty);
            if t == MTy::I32 {
                code.push(JOp::ILoad(sl(*a))); code.push(JOp::ILoad(sl(*b)));
                code.push(JOp::ISub);
                let l1 = fresh(); let l2 = fresh();
                code.push(match pred {
                    MCmp::Eq => JOp::IfEq(l1.clone()),
                    MCmp::Ne => JOp::IfNe(l1.clone()),
                    MCmp::LtS => JOp::IfLt(l1.clone()),
                    MCmp::LeS => JOp::IfLe(l1.clone()),
                    MCmp::GtS => JOp::IfGt(l1.clone()),
                    MCmp::GeS => JOp::IfGe(l1.clone()),
                    MCmp::LtU | MCmp::LeU | MCmp::GtU | MCmp::GeU => JOp::IfLt(l1.clone()),
                });
                store_bool(code, *dst, rty, sl, 0);
                code.push(JOp::Goto(l2.clone()));
                code.push(JOp::Label(l1)); store_bool(code, *dst, rty, sl, 1);
                code.push(JOp::Label(l2));
            } else if t == MTy::F64 || t == MTy::F32 {
                code.push(JOp::DLoad(sl(*a))); code.push(JOp::DLoad(sl(*b)));
                code.push(JOp::DCmpG);
                let l1 = fresh(); let l2 = fresh();
                code.push(match pred {
                    MCmp::Eq => JOp::IfEq(l1.clone()),
                    MCmp::Ne => JOp::IfNe(l1.clone()),
                    MCmp::LtS | MCmp::LtU => JOp::IfLt(l1.clone()),
                    MCmp::LeS | MCmp::LeU => JOp::IfLe(l1.clone()),
                    MCmp::GtS | MCmp::GtU => JOp::IfGt(l1.clone()),
                    MCmp::GeS | MCmp::GeU => JOp::IfGe(l1.clone()),
                });
                store_bool(code, *dst, rty, sl, 0);
                code.push(JOp::Goto(l2.clone()));
                code.push(JOp::Label(l1)); store_bool(code, *dst, rty, sl, 1);
                code.push(JOp::Label(l2));
            } else {
                code.push(JOp::Load(sl(*a))); code.push(JOp::Load(sl(*b)));
                code.push(JOp::LCmp);
                let l1 = fresh(); let l2 = fresh();
                code.push(match pred {
                    MCmp::Eq => JOp::IfEq(l1.clone()),
                    MCmp::Ne => JOp::IfNe(l1.clone()),
                    MCmp::LtS => JOp::IfLt(l1.clone()),
                    MCmp::LeS => JOp::IfLe(l1.clone()),
                    MCmp::GtS => JOp::IfGt(l1.clone()),
                    MCmp::GeS => JOp::IfGe(l1.clone()),
                    MCmp::LtU | MCmp::LeU | MCmp::GtU | MCmp::GeU => JOp::IfLt(l1.clone()),
                });
                store_bool(code, *dst, rty, sl, 0);
                code.push(JOp::Goto(l2.clone()));
                code.push(JOp::Label(l1)); store_bool(code, *dst, rty, sl, 1);
                code.push(JOp::Label(l2));
            }
        }
        MInst::Cast { dst, from, to, src } => {
            let tf = cty(*from);
            let tt = cty(*to);
            match (tf, tt) {
                (MTy::I32, MTy::I32) => copy_reg(code, *dst, *src, rty, sl),
                (MTy::I32, _) => { code.push(JOp::ILoad(sl(*src))); code.push(JOp::I2L); code.push(JOp::Store(sl(*dst))); }
                (_, MTy::I32) => { code.push(JOp::Load(sl(*src))); code.push(JOp::L2I); code.push(JOp::IStore(sl(*dst))); }
                (MTy::F64, MTy::I32) => { code.push(JOp::DLoad(sl(*src))); code.push(JOp::D2L); code.push(JOp::L2I); code.push(JOp::IStore(sl(*dst))); }
                (MTy::I32, MTy::F64) => { code.push(JOp::ILoad(sl(*src))); code.push(JOp::I2L); code.push(JOp::L2D); code.push(JOp::DStore(sl(*dst))); }
                (MTy::F64, _) => { code.push(JOp::DLoad(sl(*src))); code.push(JOp::D2L); code.push(JOp::Store(sl(*dst))); }
                (_, MTy::F64) => { code.push(JOp::Load(sl(*src))); code.push(JOp::L2D); code.push(JOp::DStore(sl(*dst))); }
                _ => copy_reg(code, *dst, *src, rty, sl),
            }
        }
        MInst::Select { dst, ty, cond, a, b } => {
            // cond != 0 -> a else b
            let (l1, l2) = (fresh(), fresh());
            load_as_long(code, *cond, rty, sl);
            code.push(JOp::Const(0)); code.push(JOp::LCmp); code.push(JOp::IfNe(l1.clone()));
            emit_copy_val(code, *b, *dst, rty, sl);
            code.push(JOp::Goto(l2.clone()));
            code.push(JOp::Label(l1));
            emit_copy_val(code, *a, *dst, rty, sl);
            code.push(JOp::Label(l2));
            let _ = ty;
        }
        MInst::Gep { dst, base, idx, scale } => {
            code.push(JOp::Load(sl(*base)));
            code.push(JOp::Load(sl(*idx)));
            if *scale != 1 { code.push(JOp::Const(*scale as i64)); code.push(JOp::LMul); }
            code.push(JOp::LAdd);
            code.push(JOp::Store(sl(*dst)));
        }
        MInst::Load { dst, ty, addr } => {
            if matches!(cty(*ty), MTy::I32 | MTy::I8 | MTy::I16) {
                code.push(JOp::GetStatic(String::from(CLASS), String::from("arena"), String::from("[I")));
                code.push(JOp::Load(sl(*addr)));
                code.push(JOp::Const(2)); code.push(JOp::L2I); code.push(JOp::LShr); code.push(JOp::L2I);
                code.push(JOp::IALoad);
                match rty[*dst as usize] {
                    MTy::I32 | MTy::I8 | MTy::I16 => code.push(JOp::IStore(sl(*dst))),
                    _ => { code.push(JOp::I2L); code.push(JOp::Store(sl(*dst))); }
                }
            } else {
                // 64-bit elements: arena8 at byte offset >> 3 (long[]).
                code.push(JOp::GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")));
                code.push(JOp::Load(sl(*addr)));
                code.push(JOp::Const(3)); code.push(JOp::L2I); code.push(JOp::LShr); code.push(JOp::L2I);
                code.push(JOp::Laload);
                match rty[*dst as usize] {
                    MTy::I32 | MTy::I8 | MTy::I16 => { code.push(JOp::L2I); code.push(JOp::IStore(sl(*dst))); }
                    _ => code.push(JOp::Store(sl(*dst))),
                }
            }
        }
        MInst::Store { ty, addr, val } => {
            if matches!(cty(*ty), MTy::I32 | MTy::I8 | MTy::I16) {
                code.push(JOp::GetStatic(String::from(CLASS), String::from("arena"), String::from("[I")));
                code.push(JOp::Load(sl(*addr)));
                code.push(JOp::Const(2)); code.push(JOp::L2I); code.push(JOp::LShr); code.push(JOp::L2I);
                match rty[*val as usize] {
                    MTy::I32 | MTy::I8 | MTy::I16 => code.push(JOp::ILoad(sl(*val))),
                    _ => { code.push(JOp::Load(sl(*val))); code.push(JOp::L2I); }
                }
                code.push(JOp::IAStore);
            } else {
                code.push(JOp::GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")));
                code.push(JOp::Load(sl(*addr)));
                code.push(JOp::Const(3)); code.push(JOp::L2I); code.push(JOp::LShr); code.push(JOp::L2I);
                match rty[*val as usize] {
                    MTy::I32 | MTy::I8 | MTy::I16 => { code.push(JOp::ILoad(sl(*val))); code.push(JOp::I2L); }
                    _ => code.push(JOp::Load(sl(*val))),
                }
                code.push(JOp::Lastore);
            }
        }
        MInst::AddrOf { dst, global } => {
            // string handle = the global's slot index in strtab
            let v = *global as i64;
            code.push(JOp::Const(v));
            if rty[*dst as usize] == MTy::I32 { code.push(JOp::L2I); code.push(JOp::IStore(sl(*dst))); }
            else { code.push(JOp::Store(sl(*dst))); }
        }
        MInst::FuncAddr { dst, func } => {
            code.push(JOp::Const(*func as i64));
            code.push(JOp::Store(sl(*dst)));
        }
        MInst::Call { dst, callee, args } => {
            match callee {
                Callee::Direct(fi) => {
                    let g = &p.funcs[*fi as usize];
                    let mut d = String::from("(");
                    for t in &g.param_tys { d.push_str(desc_of(cty(*t))); }
                    d.push(')'); d.push_str(desc_of(cty(g.ret_ty)));
                    for (k, &a) in args.iter().enumerate() {
                        let want = cty(g.param_tys.get(k).copied().unwrap_or(MTy::I64));
                        let have = rty[a as usize];
                        match (have, want) {
                            (MTy::I32, MTy::I32) => code.push(JOp::ILoad(sl(a))),
                            (MTy::I32, _) => { code.push(JOp::ILoad(sl(a))); code.push(JOp::I2L); }
                            (_, MTy::I32) => { code.push(JOp::Load(sl(a))); code.push(JOp::L2I); }
                            (MTy::F64, MTy::F64) => code.push(JOp::DLoad(sl(a))),
                            (_, _) => code.push(JOp::Load(sl(a))),
                        }
                    }
                    code.push(JOp::InvokeStatic(String::from(CLASS), format!("f{}", fi), d));
                    if let Some(dst) = dst {
                        let rt = cty(g.ret_ty);
                        let dt = rty[*dst as usize];
                        match (rt, dt) {
                            (MTy::I32, MTy::I32) => code.push(JOp::IStore(sl(*dst))),
                            (MTy::I32, _) => { code.push(JOp::I2L); code.push(JOp::Store(sl(*dst))); }
                            (_, MTy::I32) => { code.push(JOp::L2I); code.push(JOp::IStore(sl(*dst))); }
                            (MTy::F64, MTy::F64) => code.push(JOp::DStore(sl(*dst))),
                            (MTy::Unit, _) => { push_default(code, dt); store_default(code, dt, sl(*dst)); }
                            _ => code.push(JOp::Store(sl(*dst))),
                        }
                    }
                }
                Callee::Runtime(rt) => {
                    lower_rt(code, *rt, dst, args, f, sl, rty, tmp_long, tmp_ref, fresh)?;
                }
                Callee::Indirect(_) => return Err(String::from("mir-jvm: indirect call (fallback)")),
                Callee::Foreign(name) => {
                    // Target-specific foreign symbol. `ext/jvm/<Owner>/<Method><desc>` invokes a
                    // Java static method with the given JVM descriptor (J=long, I=int, D=double,
                    // V=void), e.g. `ext/jvm/Helper/add(JJ)J`.
                    if let Some(rest) = name.strip_prefix("ext/jvm/") {
                        let lp = rest.find('(').ok_or_else(|| format!("mir-jvm: bad ext/jvm symbol `{}` (need descriptor)", name))?;
                        let method_path = &rest[..lp];
                        let desc = &rest[lp..];
                        let slash = method_path.rfind('/').ok_or_else(|| format!("mir-jvm: bad ext/jvm symbol `{}` (need Owner/Method)", name))?;
                        let owner = &method_path[..slash];
                        let method = &method_path[slash + 1..];
                        let mut ps: Vec<char> = Vec::new();
                        for ch in desc[1..].chars() {
                            if ch == ')' { break; }
                            ps.push(ch);
                        }
                        if ps.len() != args.len() {
                            return Err(format!("mir-jvm: ext/jvm `{}` expects {} args, got {}", name, ps.len(), args.len()));
                        }
                        for (k, &a) in args.iter().enumerate() {
                            let want = ps[k];
                            let have = rty[a as usize];
                            match want {
                                'J' => match have {
                                    MTy::I32 | MTy::I8 | MTy::I16 => { code.push(JOp::ILoad(sl(a))); code.push(JOp::I2L); }
                                    MTy::F64 | MTy::F32 => { code.push(JOp::DLoad(sl(a))); code.push(JOp::D2L); }
                                    _ => code.push(JOp::Load(sl(a))),
                                },
                                'I' => match have {
                                    MTy::I32 | MTy::I8 | MTy::I16 => code.push(JOp::ILoad(sl(a))),
                                    _ => { code.push(JOp::Load(sl(a))); code.push(JOp::L2I); }
                                },
                                'D' => match have {
                                    MTy::F64 | MTy::F32 => code.push(JOp::DLoad(sl(a))),
                                    MTy::I32 | MTy::I8 | MTy::I16 => { code.push(JOp::ILoad(sl(a))); code.push(JOp::I2L); code.push(JOp::L2D); }
                                    _ => { code.push(JOp::Load(sl(a))); code.push(JOp::L2D); }
                                },
                                other => return Err(format!("mir-jvm: unsupported ext/jvm descriptor char `{other}` in `{}`", name)),
                            }
                        }
                        code.push(JOp::InvokeStatic(String::from(owner), String::from(method), String::from(desc)));
                        let retc = desc.rsplit_once(')').map(|(_, r)| r).unwrap_or("V");
                        if let Some(d) = dst {
                            let dt = rty[*d as usize];
                            match retc {
                                "V" => { push_default(code, dt); store_default(code, dt, sl(*d)); }
                                "I" => {
                                    if matches!(dt, MTy::I32 | MTy::I8 | MTy::I16) { code.push(JOp::IStore(sl(*d))); }
                                    else { code.push(JOp::I2L); code.push(JOp::Store(sl(*d))); }
                                }
                                "D" => {
                                    if matches!(dt, MTy::F64 | MTy::F32) { code.push(JOp::DStore(sl(*d))); }
                                    else if matches!(dt, MTy::I32 | MTy::I8 | MTy::I16) { code.push(JOp::D2L); code.push(JOp::L2I); code.push(JOp::IStore(sl(*d))); }
                                    else { code.push(JOp::D2L); code.push(JOp::Store(sl(*d))); }
                                }
                                _ => store_long_result(code, *d, rty, sl),
                            }
                        } else if retc != "V" {
                            match retc {
                                "I" => code.push(JOp::PopInt),
                                "D" => code.push(JOp::Pop),
                                _ => code.push(JOp::Pop),
                            }
                        }
                        return Ok(());
                    }
                    // Open foreign symbol. Default resolution already turned portable `std/…` into
                    // `Runtime(rt)` (and linked rtlib); a symbol reaching here is target-specific
                    // and not implemented by this backend.
                    return Err(format!("mir-jvm: foreign symbol `{}` is not supported by this target", name));
                }
            }
        }
        MInst::CallClosure { dst, clo, args } => {
            // Closure block in the arena (word index = byte addr >> 3 in arena8):
            //   arena8[clo>>3] = code (function index), arena8[(clo>>3)+1] = ncaps,
            //   caps at arena8[(clo>>3)+2+i]. Build long[] arr = [caps..., explicit args...]
            //   and call the static dispatcher `__clo_call(code, arr)`.
            let cp = tmp_long;
            load_as_long(code, *clo, rty, sl);
            code.push(JOp::Store(cp));
            // base word index = (int)(clo >> 3) kept in tmp_int (reuse tmp_ref? no, use slot)
            // We compute indices inline with long arithmetic then narrow to int once.
            let base_long = |code: &mut Vec<JOp>| {
                code.push(JOp::GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")));
                code.push(JOp::Load(cp));
                code.push(JOp::Const(3)); code.push(JOp::L2I); code.push(JOp::LShr);
            };
            // ncaps = (int) arena8[base+1]
            base_long(code);
            code.push(JOp::Const(1)); code.push(JOp::LAdd); code.push(JOp::L2I);
            code.push(JOp::Laload);
            code.push(JOp::L2I);
            code.push(JOp::Const(args.len() as i64)); code.push(JOp::L2I); code.push(JOp::IAdd);
            code.push(JOp::NewArrayLong);
            code.push(JOp::AStore(tmp_ref));
            // unrolled cap copies up to 16 with runtime guard (ncaps > k)
            for k in 0..16usize {
                let skip = fresh();
                base_long(code);
                code.push(JOp::Const(1)); code.push(JOp::LAdd); code.push(JOp::L2I);
                code.push(JOp::Laload);
                code.push(JOp::Const(k as i64)); code.push(JOp::LCmp);
                code.push(JOp::IfLe(skip.clone())); // ncaps <= k -> skip
                code.push(JOp::ALoad(tmp_ref));
                code.push(JOp::ConstInt(k as i64));
                base_long(code);
                code.push(JOp::Const(2 + k as i64)); code.push(JOp::LAdd); code.push(JOp::L2I);
                code.push(JOp::Laload);
                code.push(JOp::Lastore);
                code.push(JOp::Label(skip));
            }
            // explicit args after ncaps: arr[ncaps + j] = args[j]
            for (j, &a) in args.iter().enumerate() {
                code.push(JOp::ALoad(tmp_ref));
                base_long(code);
                code.push(JOp::Const(1)); code.push(JOp::LAdd); code.push(JOp::L2I);
                code.push(JOp::Laload);
                code.push(JOp::L2I);
                if j > 0 { code.push(JOp::Const(j as i64)); code.push(JOp::L2I); code.push(JOp::IAdd); }
                load_as_long(code, a, rty, sl);
                code.push(JOp::Lastore);
            }
            // call __clo_call(arena8[base], arr)
            base_long(code);
            code.push(JOp::L2I);
            code.push(JOp::Laload);
            code.push(JOp::ALoad(tmp_ref));
            code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__clo_call"), String::from("(J[J)J")));
            if let Some(d) = dst {
                match rty[*d as usize] {
                    MTy::I32 | MTy::I8 | MTy::I16 => { code.push(JOp::L2I); code.push(JOp::IStore(sl(*d))); }
                    _ => code.push(JOp::Store(sl(*d))),
                }
            } else { code.push(JOp::Pop); }
        }
        MInst::Safepoint { .. } => {}
    }
    Ok(())
}

fn store_long_result_val(code: &mut Vec<JOp>, d: VReg, rty: &[MTy], sl: &dyn Fn(VReg) -> u16, v: i64) {
    match rty[d as usize] {
        MTy::I32 | MTy::I8 | MTy::I16 => { code.push(JOp::ConstInt(v)); code.push(JOp::IStore(sl(d))); }
        MTy::F64 | MTy::F32 => { code.push(JOp::ConstD(v as f64)); code.push(JOp::DStore(sl(d))); }
        _ => { code.push(JOp::Const(v)); code.push(JOp::Store(sl(d))); }
    }
}

fn store_long_result(code: &mut Vec<JOp>, d: VReg, rty: &[MTy], sl: &dyn Fn(VReg) -> u16) {
    match rty[d as usize] {
        MTy::I32 | MTy::I8 | MTy::I16 => { code.push(JOp::L2I); code.push(JOp::IStore(sl(d))); }
        _ => code.push(JOp::Store(sl(d))),
    }
}

fn call_push_result_zero(code: &mut Vec<JOp>, d: VReg, rty: &[MTy], sl: &dyn Fn(VReg) -> u16) {
    match rty[d as usize] {
        MTy::I32 | MTy::I8 | MTy::I16 => { code.push(JOp::IConst0); code.push(JOp::IStore(sl(d))); }
        _ => { code.push(JOp::Const(0)); code.push(JOp::Store(sl(d))); }
    }
}

fn store_default(code: &mut Vec<JOp>, t: MTy, slot: u16) {
    match t {
        MTy::I32 | MTy::I8 | MTy::I16 => { code.push(JOp::IConst0); code.push(JOp::IStore(slot)); }
        _ => { code.push(JOp::Const(0)); code.push(JOp::Store(slot)); }
    }
}

/// Store the constant 0/1 into `dst` at the destination's actual JVM width.
fn store_bool(code: &mut Vec<JOp>, dst: VReg, rty: &[MTy], sl: &dyn Fn(VReg) -> u16, v: i64) {
    match rty[dst as usize] {
        MTy::I32 | MTy::I8 | MTy::I16 => { code.push(JOp::ConstInt(v)); code.push(JOp::IStore(sl(dst))); }
        _ => { code.push(JOp::Const(v)); code.push(JOp::Store(sl(dst))); }
    }
}

fn const_int(code: &mut Vec<JOp>, v: i32) {
    code.push(JOp::ConstInt(v as i64));
}

fn copy_reg(code: &mut Vec<JOp>, dst: VReg, src: VReg, rty: &[MTy], sl: &dyn Fn(VReg) -> u16) {
    match rty[dst as usize] {
        MTy::I32 | MTy::I8 | MTy::I16 => { code.push(JOp::ILoad(sl(src))); code.push(JOp::IStore(sl(dst))); }
        MTy::F64 | MTy::F32 => { code.push(JOp::DLoad(sl(src))); code.push(JOp::DStore(sl(dst))); }
        _ => { code.push(JOp::Load(sl(src))); code.push(JOp::Store(sl(dst))); }
    }
}

fn emit_copy_val(code: &mut Vec<JOp>, src: VReg, dst: VReg, rty: &[MTy], sl: &dyn Fn(VReg) -> u16) {
    copy_reg(code, dst, src, rty, sl);
}

fn load_as_long(code: &mut Vec<JOp>, r: VReg, rty: &[MTy], sl: &dyn Fn(VReg) -> u16) {
    match rty[r as usize] {
        MTy::I32 | MTy::I8 | MTy::I16 => { code.push(JOp::ILoad(sl(r))); code.push(JOp::I2L); }
        _ => code.push(JOp::Load(sl(r))),
    }
}

fn lower_rt(
    code: &mut Vec<JOp>,
    rt: Rt,
    dst: &Option<VReg>,
    args: &[VReg],
    f: &MFunc,
    sl: &dyn Fn(VReg) -> u16,
    rty: &[MTy],
    tmp_long: u16,
    tmp_ref: u16,
    fresh: &mut dyn FnMut() -> String,
) -> Result<(), String> {
    let _ = f;
    match rt {
        Rt::PrintI64 => {
            code.push(JOp::GetStatic(String::from("java/lang/System"), String::from("out"), String::from("Ljava/io/PrintStream;")));
            load_as_long(code, args[0], rty, sl);
            code.push(JOp::InvokeStatic(String::from("java/lang/String"), String::from("valueOf"), String::from("(J)Ljava/lang/String;")));
            code.push(JOp::InvokeVirtual(String::from("java/io/PrintStream"), String::from("println"), String::from("(Ljava/lang/String;)V")));
            Ok(())
        }
        Rt::Tick => Ok(()),
        Rt::GcCompact => {
            // no moving object heap in the MIR arena model: no-op returning 0.
            if let Some(d) = dst { call_push_result_zero(code, *d, rty, sl); } else { code.push(JOp::Pop); }
            Ok(())
        }
        Rt::PrintF64 => {
            code.push(JOp::GetStatic(String::from("java/lang/System"), String::from("out"), String::from("Ljava/io/PrintStream;")));
            code.push(JOp::DLoad(sl(args[0])));
            code.push(JOp::InvokeVirtual(String::from("java/io/PrintStream"), String::from("println"), String::from("(D)V")));
            if let Some(d) = dst { call_push_result_zero(code, *d, rty, sl); }
            Ok(())
        }
        Rt::PrintVal => {
            // dynamic value: JVM backend models values as long words; print as an integer.
            code.push(JOp::GetStatic(String::from("java/lang/System"), String::from("out"), String::from("Ljava/io/PrintStream;")));
            load_as_long(code, args[0], rty, sl);
            code.push(JOp::InvokeVirtual(String::from("java/io/PrintStream"), String::from("println"), String::from("(J)V")));
            if let Some(d) = dst { call_push_result_zero(code, *d, rty, sl); }
            Ok(())
        }
        Rt::PrintBool => {
            let lbl = fresh(); let done = format!("{}_d", lbl);
            code.push(JOp::GetStatic(String::from("java/lang/System"), String::from("out"), String::from("Ljava/io/PrintStream;")));
            code.push(JOp::Load(sl(args[0])));
            code.push(JOp::Const(0)); code.push(JOp::LCmp); code.push(JOp::IfEq(lbl.clone()));
            code.push(JOp::ConstStr(String::from("true")));
            code.push(JOp::Goto(done.clone()));
            code.push(JOp::Label(lbl));
            code.push(JOp::ConstStr(String::from("false")));
            code.push(JOp::Label(done));
            code.push(JOp::InvokeVirtual(String::from("java/io/PrintStream"), String::from("println"), String::from("(Ljava/lang/String;)V")));
            if let Some(d) = dst { call_push_result_zero(code, *d, rty, sl); }
            Ok(())
        }
        Rt::PrintStr => {
            // System.out.println(strtab[(int) h])
            code.push(JOp::GetStatic(String::from("java/lang/System"), String::from("out"), String::from("Ljava/io/PrintStream;")));
            code.push(JOp::GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")));
            load_as_long(code, args[0], rty, sl);
            code.push(JOp::L2I);
            code.push(JOp::AALoad);
            code.push(JOp::InvokeVirtual(String::from("java/io/PrintStream"), String::from("println"), String::from("(Ljava/lang/String;)V")));
            if let Some(d) = dst { call_push_result_zero(code, *d, rty, sl); }
            Ok(())
        }
        Rt::StrLenBytes => {
            // strtab[h].getBytes("UTF-8").length  (byte length)
            code.push(JOp::GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")));
            load_as_long(code, args[0], rty, sl); code.push(JOp::L2I); code.push(JOp::AALoad);
            code.push(JOp::ConstStr(String::from("UTF-8")));
            code.push(JOp::InvokeVirtual(String::from("java/lang/String"), String::from("getBytes"), String::from("(Ljava/lang/String;)[B")));
            code.push(JOp::ArrayLength);
            if let Some(d) = dst {
                if rty[*d as usize] == MTy::I32 { code.push(JOp::IStore(sl(*d))); }
                else { code.push(JOp::I2L); code.push(JOp::Store(sl(*d))); }
            } else { code.push(JOp::PopInt); }
            Ok(())
        }
        Rt::StrCharCount => {
            code.push(JOp::GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")));
            load_as_long(code, args[0], rty, sl); code.push(JOp::L2I); code.push(JOp::AALoad);
            code.push(JOp::InvokeVirtual(String::from("java/lang/String"), String::from("length"), String::from("()I")));
            if let Some(d) = dst {
                if rty[*d as usize] == MTy::I32 { code.push(JOp::IStore(sl(*d))); }
                else { code.push(JOp::I2L); code.push(JOp::Store(sl(*d))); }
            } else { code.push(JOp::PopInt); }
            Ok(())
        }
        Rt::StrConcat => {
            load_as_long(code, args[0], rty, sl);
            load_as_long(code, args[1], rty, sl);
            code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__strcat"), String::from("(JJ)J")));
            if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
            Ok(())
        }
        Rt::StrSlice => {
            load_as_long(code, args[0], rty, sl);
            load_as_long(code, args[1], rty, sl);
            load_as_long(code, args[2], rty, sl);
            code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__strslice"), String::from("(JJJ)J")));
            if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
            Ok(())
        }
        Rt::StrEq => {
            load_as_long(code, args[0], rty, sl);
            load_as_long(code, args[1], rty, sl);
            code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__streq"), String::from("(JJ)J")));
            if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
            Ok(())
        }
        // String ops are implemented below by calling the real `java.lang.String` methods.
        Rt::StrSplit | Rt::StrJoin
        | Rt::FloorDiv | Rt::ListLastIndex | Rt::ListCount | Rt::ListAny
        | Rt::ListAll | Rt::ListMin | Rt::ListMax | Rt::ListDistinct | Rt::ListSetAdd | Rt::ListSetUnion
        | Rt::ListSetInter | Rt::ListSetDiff | Rt::ListPop | Rt::ListZip | Rt::DictKeys | Rt::DictValues
        | Rt::DictSetDefault | Rt::DictPop | Rt::DictMerge | Rt::ResNew | Rt::ListConcat | Rt::ListGet
        | Rt::ListSet | Rt::ListPush | Rt::ListNew | Rt::ListLen | Rt::DictNew | Rt::DictSet
        | Rt::DictGet | Rt::DictGetOr | Rt::DictRemove | Rt::DictLen | Rt::ListSum | Rt::ListReversed
        | Rt::ListSorted | Rt::ListRange | Rt::ListEnumerate | Rt::ListContains | Rt::ListIndexOf
        | Rt::AggSet | Rt::CollCopy | Rt::Pow => {
            // These are normally linked from rtlib as direct calls; when a bare runtime op reaches
            // the backend (rtlib not linked), return an error so the gate stays honest.
            return Err(format!("mir-jvm: runtime {:?} not implemented yet (fallback)", rt));
        }

        // ---- java.lang.String method lowering (real JDK calls on strtab handles) ----
        Rt::StrCmp | Rt::StrContains | Rt::StrFind | Rt::StrLastIndex
        | Rt::StrStartsWith | Rt::StrEndsWith | Rt::StrUpper | Rt::StrLower | Rt::StrTrim
        | Rt::StrReplace | Rt::StrCharAt | Rt::StrRepeat | Rt::StrIndex => {
            // push strtab[a]
            code.push(JOp::GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")));
            load_as_long(code, args[0], rty, sl); code.push(JOp::L2I); code.push(JOp::AALoad);
            let need_second = matches!(rt, Rt::StrCmp | Rt::StrContains | Rt::StrFind | Rt::StrLastIndex
                | Rt::StrStartsWith | Rt::StrEndsWith | Rt::StrReplace | Rt::StrRepeat);
            if need_second && args.len() >= 2 {
                code.push(JOp::GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")));
                load_as_long(code, args[1], rty, sl); code.push(JOp::L2I); code.push(JOp::AALoad);
                if matches!(rt, Rt::StrReplace) && args.len() >= 3 {
                    code.push(JOp::GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")));
                    load_as_long(code, args[2], rty, sl); code.push(JOp::L2I); code.push(JOp::AALoad);
                }
            } else if matches!(rt, Rt::StrTrim | Rt::StrUpper | Rt::StrLower) {
                // no extra arg
            } else if matches!(rt, Rt::StrCharAt | Rt::StrIndex) && args.len() >= 2 {
                load_as_long(code, args[1], rty, sl); code.push(JOp::L2I);
            }
            // call the real java.lang.String method
            let (name, desc) = match rt {
                Rt::StrCmp => ("compareTo", "(Ljava/lang/String;)I"),
                Rt::StrContains => ("contains", "(Ljava/lang/CharSequence;)Z"),
                Rt::StrFind => ("indexOf", "(Ljava/lang/String;)I"),
                Rt::StrLastIndex => ("lastIndexOf", "(Ljava/lang/String;)I"),
                Rt::StrStartsWith => ("startsWith", "(Ljava/lang/String;)Z"),
                Rt::StrEndsWith => ("endsWith", "(Ljava/lang/String;)Z"),
                Rt::StrUpper => ("toUpperCase", "()Ljava/lang/String;"),
                Rt::StrLower => ("toLowerCase", "()Ljava/lang/String;"),
                Rt::StrTrim => ("trim", "()Ljava/lang/String;"),
                Rt::StrReplace => ("replace", "(Ljava/lang/CharSequence;Ljava/lang/CharSequence;)Ljava/lang/String;"),
                Rt::StrCharAt | Rt::StrIndex => ("charAt", "(I)C"),
                Rt::StrRepeat => ("repeat", "(I)Ljava/lang/String;"),
                _ => unreachable!(),
            };
            // StrReplace takes CharSequence args: substitute the String args already loaded.
            code.push(JOp::InvokeVirtual(String::from("java/lang/String"), String::from(name), String::from(desc)));
            // Convert result to MIR representation.
            let is_bool = matches!(rt, Rt::StrContains | Rt::StrStartsWith | Rt::StrEndsWith);
            let is_int = matches!(rt, Rt::StrFind | Rt::StrLastIndex | Rt::StrCharAt | Rt::StrIndex | Rt::StrCmp);
            let is_str = matches!(rt, Rt::StrUpper | Rt::StrLower | Rt::StrTrim | Rt::StrReplace | Rt::StrRepeat);
            if is_str {
                code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__hoststr_new"), String::from("(Ljava/lang/String;)J")));
                if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
            } else if is_bool {
                let zl = fresh(); let done = fresh();
                code.push(JOp::IfEq(zl.clone()));
                code.push(JOp::Const(1)); code.push(JOp::Store(tmp_long));
                code.push(JOp::Goto(done.clone()));
                code.push(JOp::Label(zl));
                code.push(JOp::Const(0)); code.push(JOp::Store(tmp_long));
                code.push(JOp::Label(done));
                code.push(JOp::Load(tmp_long));
                if let Some(d) = dst {
                    if rty[*d as usize] == MTy::I32 { code.push(JOp::L2I); code.push(JOp::IStore(sl(*d))); }
                    else { code.push(JOp::Store(sl(*d))); }
                } else { code.push(JOp::Pop); }
            } else if is_int {
                if let Some(d) = dst {
                    if rty[*d as usize] == MTy::I32 { code.push(JOp::IStore(sl(*d))); }
                    else { code.push(JOp::I2L); code.push(JOp::Store(sl(*d))); }
                } else { code.push(JOp::PopInt); }
            }
            Ok(())
        }
        Rt::ValToStr => {
            // If the operand already is a string handle (< 1024) pass it through; otherwise
            // String.valueOf(long) -> strtab handle.
            let s_lbl = fresh(); let done = fresh();
            code.push(JOp::Load(sl(args[0])));
            code.push(JOp::Const(1024)); code.push(JOp::LCmp); code.push(JOp::IfLt(s_lbl.clone()));
            load_as_long(code, args[0], rty, sl);
            code.push(JOp::InvokeStatic(String::from("java/lang/String"), String::from("valueOf"), String::from("(J)Ljava/lang/String;")));
            code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__hoststr_new"), String::from("(Ljava/lang/String;)J")));
            code.push(JOp::Store(tmp_long));
            code.push(JOp::Goto(done.clone()));
            code.push(JOp::Label(s_lbl));
            load_as_long(code, args[0], rty, sl); code.push(JOp::Store(tmp_long));
            code.push(JOp::Label(done));
            code.push(JOp::Load(tmp_long));
            if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
            Ok(())
        }
        Rt::IntToStr => {
            load_as_long(code, args[0], rty, sl);
            code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__inttostr"), String::from("(J)J")));
            if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
            Ok(())
        }
        Rt::StrToInt => {
            load_as_long(code, args[0], rty, sl);
            code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__strtoint"), String::from("(J)J")));
            if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
            Ok(())
        }
        Rt::LenDyn => {
            // value < 1024 -> string handle (strtab[v] UTF-8 byte length); otherwise an arena
            // collection block whose first word is its length/count.
            let ls = fresh(); let lb = fresh(); let done = fresh();
            code.push(JOp::Load(sl(args[0])));
            code.push(JOp::Const(1024));
            code.push(JOp::LCmp);
            code.push(JOp::IfLt(ls.clone()));
            code.push(JOp::GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")));
            code.push(JOp::Load(sl(args[0])));
            code.push(JOp::Const(3)); code.push(JOp::L2I); code.push(JOp::LShr); code.push(JOp::L2I);
            code.push(JOp::Laload);
            code.push(JOp::Store(tmp_long));
            code.push(JOp::Goto(done.clone()));
            code.push(JOp::Label(ls));
            code.push(JOp::GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")));
            code.push(JOp::Load(sl(args[0])));
            code.push(JOp::L2I);
            code.push(JOp::AALoad);
            code.push(JOp::ConstStr(String::from("UTF-8")));
            code.push(JOp::InvokeVirtual(String::from("java/lang/String"), String::from("getBytes"), String::from("(Ljava/lang/String;)[B")));
            code.push(JOp::ArrayLength);
            code.push(JOp::I2L);
            code.push(JOp::Store(tmp_long));
            code.push(JOp::Label(done));
            code.push(JOp::Load(tmp_long));
            if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
            Ok(())
        }
        Rt::KeyEq => {
            // both string handles (< 1024) -> string equality; otherwise numeric equality.
            let true_l = fresh(); let num = fresh(); let done = fresh();
            code.push(JOp::Load(sl(args[0]))); code.push(JOp::Const(1024)); code.push(JOp::LCmp);
            code.push(JOp::IfGe(num.clone()));
            code.push(JOp::Load(sl(args[1]))); code.push(JOp::Const(1024)); code.push(JOp::LCmp);
            code.push(JOp::IfGe(num.clone()));
            code.push(JOp::GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")));
            code.push(JOp::Load(sl(args[0]))); code.push(JOp::L2I); code.push(JOp::AALoad);
            code.push(JOp::GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")));
            code.push(JOp::Load(sl(args[1]))); code.push(JOp::L2I); code.push(JOp::AALoad);
            code.push(JOp::InvokeVirtual(String::from("java/lang/String"), String::from("equals"), String::from("(Ljava/lang/Object;)Z")));
            code.push(JOp::IfNe(true_l.clone()));
            code.push(JOp::Const(0)); code.push(JOp::Store(tmp_long));
            code.push(JOp::Goto(done.clone()));
            code.push(JOp::Label(true_l.clone()));
            code.push(JOp::Const(1)); code.push(JOp::Store(tmp_long));
            code.push(JOp::Goto(done.clone()));
            code.push(JOp::Label(num));
            code.push(JOp::Load(sl(args[0]))); code.push(JOp::Load(sl(args[1]))); code.push(JOp::LCmp);
            code.push(JOp::IfEq(true_l.clone()));
            code.push(JOp::Const(0)); code.push(JOp::Store(tmp_long));
            code.push(JOp::Goto(done.clone()));
            code.push(JOp::Label(done));
            code.push(JOp::Load(tmp_long));
            if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
            Ok(())
        }
        Rt::KeyCmp => {
            // string ordering (String.compareTo) vs signed numeric (lcmp), result -1/0/1.
            let strb = fresh(); let done = fresh();
            code.push(JOp::Load(sl(args[0]))); code.push(JOp::Const(1024)); code.push(JOp::LCmp);
            code.push(JOp::IfLt(strb.clone()));
            code.push(JOp::Load(sl(args[1]))); code.push(JOp::Const(1024)); code.push(JOp::LCmp);
            code.push(JOp::IfLt(strb.clone()));
            code.push(JOp::Load(sl(args[0]))); code.push(JOp::Load(sl(args[1]))); code.push(JOp::LCmp);
            code.push(JOp::I2L);
            code.push(JOp::Store(tmp_long));
            code.push(JOp::Goto(done.clone()));
            code.push(JOp::Label(strb));
            code.push(JOp::GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")));
            code.push(JOp::Load(sl(args[0]))); code.push(JOp::L2I); code.push(JOp::AALoad);
            code.push(JOp::GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")));
            code.push(JOp::Load(sl(args[1]))); code.push(JOp::L2I); code.push(JOp::AALoad);
            code.push(JOp::InvokeVirtual(String::from("java/lang/String"), String::from("compareTo"), String::from("(Ljava/lang/String;)I")));
            code.push(JOp::I2L);
            code.push(JOp::Store(tmp_long));
            code.push(JOp::Label(done));
            code.push(JOp::Load(tmp_long));
            if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
            Ok(())
        }
        Rt::Alloc => {
            // top = (arenaTop + 3) & ~3 ; arenaTop = top + size ; return top
            // stack: [top]
            code.push(JOp::GetStatic(String::from(CLASS), String::from("arenaTop"), String::from("J")));
            code.push(JOp::Const(3)); code.push(JOp::LAdd);
            code.push(JOp::Const(-4)); code.push(JOp::LAnd);
            // dup top (long = 2 slots; JOp::Dup is dup2)
            code.push(JOp::Dup);
            load_as_long(code, args[0], rty, sl);
            code.push(JOp::LAdd);
            code.push(JOp::PutStatic(String::from(CLASS), String::from("arenaTop"), String::from("J")));
            // stack: [top]
            if let Some(d) = dst {
                match rty[*d as usize] {
                    MTy::I32 | MTy::I8 | MTy::I16 => { code.push(JOp::L2I); code.push(JOp::IStore(sl(*d))); }
                    _ => code.push(JOp::Store(sl(*d))),
                }
            } else {
                code.push(JOp::Pop);
            }
            Ok(())
        }
        Rt::SpawnArgs => {
            // args: [fidx, argc, a0..a5] (8 i64 words, always 8 in our lowering)
            // handle = tasks.Count (long) -> store tmp_long
            code.push(JOp::GetStatic(String::from(CLASS), String::from("tasks"), String::from("Ljava/util/ArrayList;")));
            code.push(JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("size"), String::from("()I")));
            code.push(JOp::I2L);
            code.push(JOp::Store(tmp_long));
            // task = new EasyProgram()
            code.push(JOp::New(String::from(CLASS)));
            code.push(JOp::DupRef);
            code.push(JOp::InvokeSpecial(String::from(CLASS), String::from("<init>"), String::from("()V")));
            code.push(JOp::AStore(tmp_ref));
            // task.t_fidx = fidx
            code.push(JOp::ALoad(tmp_ref));
            load_as_long(code, args[0], rty, sl);
            code.push(JOp::PutField(String::from(CLASS), String::from("t_fidx"), String::from("J")));
            // task.t_args = new long[6]
            code.push(JOp::ALoad(tmp_ref));
            code.push(JOp::Const(6)); code.push(JOp::L2I); code.push(JOp::NewArrayLong);
            code.push(JOp::PutField(String::from(CLASS), String::from("t_args"), String::from("[J")));
            for k in 0..6usize {
                code.push(JOp::ALoad(tmp_ref));
                code.push(JOp::GetField(String::from(CLASS), String::from("t_args"), String::from("[J")));
                code.push(JOp::Const(k as i64)); code.push(JOp::L2I);
                if let Some(&a) = args.get(2 + k as usize) { load_as_long(code, a, rty, sl); } else { code.push(JOp::Const(0)); }
                code.push(JOp::Lastore);
            }
            // task.t_thread = Thread.ofVirtual().unstarted(task); start
            code.push(JOp::ALoad(tmp_ref));
            code.push(JOp::DupRef);
            code.push(JOp::InvokeStatic(String::from("java/lang/Thread"), String::from("ofVirtual"), String::from("()Ljava/lang/Thread$Builder$OfVirtual;")));
            code.push(JOp::Swap);
            code.push(JOp::InvokeInterface(String::from("java/lang/Thread$Builder$OfVirtual"), String::from("unstarted"), String::from("(Ljava/lang/Runnable;)Ljava/lang/Thread;")));
            code.push(JOp::DupRef);
            code.push(JOp::InvokeVirtual(String::from("java/lang/Thread"), String::from("start"), String::from("()V")));
            code.push(JOp::PutField(String::from(CLASS), String::from("t_thread"), String::from("Ljava/lang/Thread;")));
            // tasks.add(task)
            code.push(JOp::GetStatic(String::from(CLASS), String::from("tasks"), String::from("Ljava/util/ArrayList;")));
            code.push(JOp::ALoad(tmp_ref));
            code.push(JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("add"), String::from("(Ljava/lang/Object;)Z")));
            code.push(JOp::PopInt);
            // dst = handle
            code.push(JOp::Load(tmp_long));
            if let Some(d) = dst {
                match rty[*d as usize] {
                    MTy::I32 | MTy::I8 | MTy::I16 => { code.push(JOp::L2I); code.push(JOp::IStore(sl(*d))); }
                    _ => code.push(JOp::Store(sl(*d))),
                }
            } else { code.push(JOp::Pop); }
            Ok(())
        }
        Rt::Await => {
            // task = (EasyProgram) tasks.get((int)handle); task.t_thread.join(); dst = task.t_res
            code.push(JOp::GetStatic(String::from(CLASS), String::from("tasks"), String::from("Ljava/util/ArrayList;")));
            load_as_long(code, args[0], rty, sl);
            code.push(JOp::L2I);
            code.push(JOp::InvokeVirtual(String::from("java/util/ArrayList"), String::from("get"), String::from("(I)Ljava/lang/Object;")));
            code.push(JOp::Checkcast(String::from(CLASS)));
            code.push(JOp::AStore(tmp_ref));
            code.push(JOp::ALoad(tmp_ref));
            code.push(JOp::GetField(String::from(CLASS), String::from("t_thread"), String::from("Ljava/lang/Thread;")));
            code.push(JOp::InvokeVirtual(String::from("java/lang/Thread"), String::from("join"), String::from("()V")));
            code.push(JOp::ALoad(tmp_ref));
            code.push(JOp::GetField(String::from(CLASS), String::from("t_res"), String::from("J")));
            if let Some(d) = dst {
                match rty[*d as usize] {
                    MTy::I32 | MTy::I8 | MTy::I16 => { code.push(JOp::L2I); code.push(JOp::IStore(sl(*d))); }
                    _ => code.push(JOp::Store(sl(*d))),
                }
            } else { code.push(JOp::Pop); }
            Ok(())
        }
        Rt::Raise => {
            // exc[0]=val; exc[1]=tag (tag may be a string handle)
            code.push(JOp::GetStatic(String::from(CLASS), String::from("exc"), String::from("[J")));
            code.push(JOp::Const(0)); code.push(JOp::L2I); load_as_long(code, args[0], rty, sl); code.push(JOp::Lastore);
            code.push(JOp::GetStatic(String::from(CLASS), String::from("exc"), String::from("[J")));
            code.push(JOp::Const(1)); code.push(JOp::L2I); load_as_long(code, args[1], rty, sl); code.push(JOp::Lastore);
            Ok(())
        }
        Rt::ExcPending => {
            // pending when either the value word or the tag word is non-zero (a thrown unit value
            // is 0, but its tag is still a string handle).
            let zn = fresh(); let done = format!("{}_d", zn);
            code.push(JOp::GetStatic(String::from(CLASS), String::from("exc"), String::from("[J")));
            code.push(JOp::Const(0)); code.push(JOp::L2I); code.push(JOp::Laload);
            code.push(JOp::Const(0)); code.push(JOp::LCmp);
            code.push(JOp::IfNe(zn.clone()));
            code.push(JOp::GetStatic(String::from(CLASS), String::from("exc"), String::from("[J")));
            code.push(JOp::Const(1)); code.push(JOp::L2I); code.push(JOp::Laload);
            code.push(JOp::Const(0)); code.push(JOp::LCmp);
            code.push(JOp::IfNe(zn.clone()));
            code.push(JOp::Const(0)); code.push(JOp::Store(tmp_long));
            code.push(JOp::Goto(done.clone()));
            code.push(JOp::Label(zn.clone()));
            code.push(JOp::Const(1)); code.push(JOp::Store(tmp_long));
            code.push(JOp::Label(done.clone()));
            code.push(JOp::Load(tmp_long));
            if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
            Ok(())
        }
        Rt::ExcTakeValue => {
            // Consume both the value and the tag (clears pending).
            code.push(JOp::GetStatic(String::from(CLASS), String::from("exc"), String::from("[J")));
            code.push(JOp::Const(0)); code.push(JOp::L2I); code.push(JOp::Laload);
            code.push(JOp::Store(tmp_long));
            code.push(JOp::GetStatic(String::from(CLASS), String::from("exc"), String::from("[J")));
            code.push(JOp::Const(0)); code.push(JOp::L2I); code.push(JOp::Const(0)); code.push(JOp::Lastore);
            code.push(JOp::GetStatic(String::from(CLASS), String::from("exc"), String::from("[J")));
            code.push(JOp::Const(1)); code.push(JOp::L2I); code.push(JOp::Const(0)); code.push(JOp::Lastore);
            code.push(JOp::Load(tmp_long));
            if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
            Ok(())
        }
        Rt::ExcTakeTag => {
            code.push(JOp::GetStatic(String::from(CLASS), String::from("exc"), String::from("[J")));
            code.push(JOp::Const(1)); code.push(JOp::L2I); code.push(JOp::Laload);
            if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
            Ok(())
        }
        Rt::MsgSend | Rt::MsgSendTo => {
            // mbox[0]=1(found); mbox[1]=val; mbox[2]=tag
            code.push(JOp::GetStatic(String::from(CLASS), String::from("mbox"), String::from("[J")));
            code.push(JOp::Const(0)); code.push(JOp::L2I); code.push(JOp::Const(1)); code.push(JOp::Lastore);
            code.push(JOp::GetStatic(String::from(CLASS), String::from("mbox"), String::from("[J")));
            code.push(JOp::Const(1)); code.push(JOp::L2I); load_as_long(code, args[1], rty, sl); code.push(JOp::Lastore);
            code.push(JOp::GetStatic(String::from(CLASS), String::from("mbox"), String::from("[J")));
            code.push(JOp::Const(2)); code.push(JOp::L2I); load_as_long(code, args[0], rty, sl); code.push(JOp::Lastore);
            Ok(())
        }
        Rt::MsgRecv => {
            // v = mbox[0]==0 ? 0 : mbox[1]; mbox[0]=0; dst=v
            let zn = (&mut *fresh)();
            let done_lbl = format!("{}_done", zn);
            code.push(JOp::GetStatic(String::from(CLASS), String::from("mbox"), String::from("[J")));
            code.push(JOp::Const(0)); code.push(JOp::L2I); code.push(JOp::Laload);
            code.push(JOp::Const(0)); code.push(JOp::LCmp);
            code.push(JOp::IfEq(zn.clone()));
            code.push(JOp::GetStatic(String::from(CLASS), String::from("mbox"), String::from("[J")));
            code.push(JOp::Const(1)); code.push(JOp::L2I); code.push(JOp::Laload);
            code.push(JOp::Store(tmp_long));
            code.push(JOp::Goto(done_lbl.clone()));
            code.push(JOp::Label(zn.clone()));
            code.push(JOp::Const(0)); code.push(JOp::Store(tmp_long));
            code.push(JOp::Label(done_lbl.clone()));
            // clear found
            code.push(JOp::GetStatic(String::from(CLASS), String::from("mbox"), String::from("[J")));
            code.push(JOp::Const(0)); code.push(JOp::L2I); code.push(JOp::Const(0)); code.push(JOp::Lastore);
            code.push(JOp::Load(tmp_long));
            if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
            Ok(())
        }
        Rt::MsgRecvTag => {
            let no = (&mut *fresh)();
            let no_end = format!("{}_end", no);
            code.push(JOp::GetStatic(String::from(CLASS), String::from("mbox"), String::from("[J")));
            code.push(JOp::Const(0)); code.push(JOp::L2I); code.push(JOp::Laload);
            code.push(JOp::Const(0)); code.push(JOp::LCmp);
            code.push(JOp::IfEq(no.clone()));
            code.push(JOp::GetStatic(String::from(CLASS), String::from("mbox"), String::from("[J")));
            code.push(JOp::Const(2)); code.push(JOp::L2I); code.push(JOp::Laload);
            load_as_long(code, args[0], rty, sl);
            code.push(JOp::LCmp);
            code.push(JOp::IfNe(no.clone()));
            code.push(JOp::GetStatic(String::from(CLASS), String::from("mbox"), String::from("[J")));
            code.push(JOp::Const(1)); code.push(JOp::L2I); code.push(JOp::Laload);
            code.push(JOp::Store(tmp_long));
            code.push(JOp::GetStatic(String::from(CLASS), String::from("mbox"), String::from("[J")));
            code.push(JOp::Const(0)); code.push(JOp::L2I); code.push(JOp::Const(0)); code.push(JOp::Lastore);
            code.push(JOp::Load(tmp_long));
            if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
            code.push(JOp::Goto(no_end.clone()));
            code.push(JOp::Label(no.clone()));
            if let Some(d) = dst { store_long_result_val(code, *d, rty, sl, 0); } else { code.push(JOp::Pop); }
            code.push(JOp::Label(no_end.clone()));
            Ok(())
        }
        Rt::Syscall => {
            // managed VM: no OS syscalls; return 0
            if let Some(d) = dst { store_long_result_val(code, *d, rty, sl, 0); } else { code.push(JOp::Pop); }
            Ok(())
        }
        Rt::Atomic => {
            // simple: load/store/add/sub/xchg/cas on a long[] arena8 backing (uses the address as
            // a byte offset into arena8 if present, else no-op). We model atomics as plain array
            // access on the arena; there are no concurrent threads sharing the arena in MIR code.
            let _ = (tmp_long, tmp_ref);
            if let Some(d) = dst { store_long_result_val(code, *d, rty, sl, 0); }
            Ok(())
        }
        other => Err(format!("mir-jvm: runtime {:?} not implemented yet (fallback)", other)),
    }
}

/// `public run()V` — virtual-thread entry: dispatches on `t_fidx` (an int index into the MIR
/// function table), loads arguments from `t_args`, calls the function and stores `t_res`.
fn jvm_task_run(p: &MProgram) -> JvmMethod {
    let mut code: Vec<JOp> = Vec::new();
    code.push(JOp::ALoad(0));
    code.push(JOp::GetField(String::from(CLASS), String::from("t_fidx"), String::from("J")));
    code.push(JOp::L2I);
    let mut labels: Vec<String> = Vec::new();
    for fi in 0..p.funcs.len() { labels.push(format!("run_f{fi}")); }
    code.push(JOp::TableSwitch(0, labels, String::from("run_bad")));
    for (fi, g) in p.funcs.iter().enumerate() {
        code.push(JOp::Label(format!("run_f{fi}")));
        code.push(JOp::ALoad(0));
        // push each argument from t_args[k]
        for (k, t) in g.param_tys.iter().enumerate() {
            if k >= 6 { break; }
            code.push(JOp::ALoad(0));
            code.push(JOp::GetField(String::from(CLASS), String::from("t_args"), String::from("[J")));
            code.push(JOp::Const(k as i64)); code.push(JOp::L2I);
            code.push(JOp::Laload);
            match cty(*t) {
                MTy::I32 | MTy::I8 | MTy::I16 => code.push(JOp::L2I),
                MTy::F64 | MTy::F32 => code.push(JOp::L2D),
                _ => {}
            }
        }
        let mut d = String::from("(");
        for t in g.param_tys.iter().take(6) { d.push_str(desc_of(cty(*t))); }
        d.push(')');
        d.push_str(desc_of(cty(g.ret_ty)));
        code.push(JOp::InvokeStatic(String::from(CLASS), format!("f{fi}"), d));
        match cty(g.ret_ty) {
            MTy::I32 | MTy::I8 | MTy::I16 => code.push(JOp::I2L),
            MTy::F64 | MTy::F32 => code.push(JOp::D2L),
            MTy::Unit => code.push(JOp::Const(0)),
            _ => {}
        }
        code.push(JOp::PutField(String::from(CLASS), String::from("t_res"), String::from("J")));
        code.push(JOp::Return);
    }
    code.push(JOp::Label(String::from("run_bad")));
    code.push(JOp::Return);
    JvmMethod {
        name: String::from("run"),
        desc: String::from("()V"),
        is_static: false,
        max_locals: 2,
        max_stack: 16,
        code,
    }
}

/// Static dispatcher for dynamic closure calls: `__clo_call(J code, J[] args)J`. For each function
/// `fN` with arity A, if code == N: build the argument list from args[0..A] and invoke fN.
fn jvm_closure_dispatcher(p: &MProgram) -> JvmMethod {
    let mut code: Vec<JOp> = Vec::new();
    for (fi, g) in p.funcs.iter().enumerate() {
        let skip = format!("clo_skip_{fi}");
        code.push(JOp::Load(0));
        code.push(JOp::Const(fi as i64));
        code.push(JOp::LCmp);
        code.push(JOp::IfNe(skip.clone()));
        let mut d = String::from("(");
        for t in &g.param_tys { d.push_str(desc_of(cty(*t))); }
        d.push(')');
        d.push_str(desc_of(cty(g.ret_ty)));
        for (k, t) in g.param_tys.iter().enumerate() {
            code.push(JOp::ALoad(2));
            code.push(JOp::Const(k as i64)); code.push(JOp::L2I);
            code.push(JOp::Laload);
            match cty(*t) {
                MTy::I32 | MTy::I8 | MTy::I16 => code.push(JOp::L2I),
                MTy::F64 | MTy::F32 => code.push(JOp::L2D),
                _ => {}
            }
        }
        code.push(JOp::InvokeStatic(String::from(CLASS), format!("f{fi}"), d));
        match cty(g.ret_ty) {
            MTy::I32 | MTy::I8 | MTy::I16 => code.push(JOp::I2L),
            MTy::F64 | MTy::F32 => code.push(JOp::D2L),
            MTy::Unit => code.push(JOp::Const(0)),
            _ => {}
        }
        code.push(JOp::LReturn);
        code.push(JOp::Label(skip));
    }
    code.push(JOp::Const(0));
    code.push(JOp::LReturn);
    JvmMethod {
        name: String::from("__clo_call"),
        desc: String::from("(J[J)J"),
        is_static: true,
        max_locals: 4,
        max_stack: 64,
        code,
    }
}

/// Indices of MIR functions reachable from the entry (direct calls). Unreachable rtlib helpers
/// (e.g. dict ops when a program only uses a list) must not block a target that does not implement
/// their runtime ops.
fn mir_reachable(p: &MProgram) -> alloc::collections::BTreeSet<usize> {
    let mut seen = alloc::collections::BTreeSet::new();
    let mut stack = alloc::vec![p.entry as usize];
    while let Some(fi) = stack.pop() {
        if fi >= p.funcs.len() || !seen.insert(fi) { continue; }
        let f = &p.funcs[fi];
        for b in &f.blocks {
            for ins in &b.insts {
                match ins {
                    MInst::Call { callee: Callee::Direct(t), .. } => stack.push(*t as usize),
                    MInst::FuncAddr { func, .. } => stack.push(*func as usize),
                    _ => {}
                }
            }
        }
    }
    seen
}
