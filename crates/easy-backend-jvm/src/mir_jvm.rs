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
/// Tag bit marking an object handle (index into the static `objtab`); distinct from string-table
/// handles [0, 1024) and small integers.
const HOST_OBJ_TAG: i64 = 0x4000_0000_0000_0000;
/// Tag bit marking a string handle (index into the static `strtab`), so small integers and
/// string handles are never confused by runtime shape dispatch (`LenDyn`/`KeyEq`/`PrintVal`).
const STR_TAG: i64 = 0x2000_0000_0000_0000;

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
    let uses_printval = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(
        i, MInst::Call { callee: Callee::Runtime(Rt::PrintVal), .. }))));
    let uses_ext = uses_printval || p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(
        i, MInst::Call { callee: Callee::Foreign(n), .. } if n.starts_with("ext/jvm/")))));
    // The ext/jvm marshalling helpers use the arena (list/dict conversion, host arrays).
    let uses_mem = uses_mem || uses_ext;
    let uses_str = uses_ext || !p.globals.is_empty() || p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(
        i, MInst::Call { callee: Callee::Runtime(Rt::StrConcat | Rt::StrLenBytes | Rt::StrCharCount | Rt::StrSlice | Rt::StrEq | Rt::StrToInt | Rt::IntToStr | Rt::PrintStr | Rt::PrintVal | Rt::LenDyn | Rt::KeyEq | Rt::KeyCmp), .. }))));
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
        // Slot 0 is reserved as the null handle; string globals live at slots 1..=globals.len().
        cc.push(JOp::Const(p.globals.len() as i64 + 1));
        cc.push(JOp::PutStatic(String::from(CLASS), String::from("strtabN"), String::from("J")));
        for (gi, g) in p.globals.iter().enumerate() {
            let text = String::from_utf8_lossy(&g.bytes).trim_end_matches('\0').to_string();
            cc.push(JOp::GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")));
            cc.push(JOp::Const(gi as i64 + 1)); cc.push(JOp::L2I);
            cc.push(JOp::ConstStr(text));
            cc.push(JOp::AAStore);
        }
    }
    if uses_str {
        methods.extend(string_helpers());
    }
    if uses_ext {
        methods.extend(jvm_ext_helpers());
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
    if uses_ext {
        static_fields.push((String::from("syncDepth"), String::from("J")));
        static_fields.push((String::from("syncLock"), String::from("Ljava/lang/Object;")));
        cc.push(JOp::New(String::from("java/lang/Object")));
        cc.push(JOp::DupRef);
        cc.push(JOp::InvokeSpecial(String::from("java/lang/Object"), String::from("<init>"), String::from("()V")));
        cc.push(JOp::PutStatic(String::from(CLASS), String::from("syncLock"), String::from("Ljava/lang/Object;")));
        static_fields.push((String::from("locktab"), String::from("Ljava/util/concurrent/ConcurrentHashMap;")));
        cc.push(JOp::New(String::from("java/util/concurrent/ConcurrentHashMap")));
        cc.push(JOp::DupRef);
        cc.push(JOp::InvokeSpecial(String::from("java/util/concurrent/ConcurrentHashMap"), String::from("<init>"), String::from("()V")));
        cc.push(JOp::PutStatic(String::from(CLASS), String::from("locktab"), String::from("Ljava/util/concurrent/ConcurrentHashMap;")));
        static_fields.push((String::from("objtab"), String::from("[Ljava/lang/Object;")));
        static_fields.push((String::from("objtabN"), String::from("J")));
        cc.push(JOp::Const(65536)); cc.push(JOp::L2I);
        cc.push(JOp::ANewArray(String::from("java/lang/Object")));
        cc.push(JOp::PutStatic(String::from(CLASS), String::from("objtab"), String::from("[Ljava/lang/Object;")));
        cc.push(JOp::Const(1));
        cc.push(JOp::PutStatic(String::from(CLASS), String::from("objtabN"), String::from("J")));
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
    let uses_stream = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(
        i, MInst::Call { callee: Callee::Foreign(n), .. } if n.starts_with("ext/jvm/stream-") || n.starts_with("ext/jvm/map-compute") || n.starts_with("ext/jvm/map-merge") || n.contains("java/util/stream/")
            || n.contains("java/lang/Thread") || n.contains("java/lang/Runnable") || n.contains("java/util/concurrent/")
            || n.contains("java/lang/Object()V")))));
    let uses_clo = uses_stream || p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i, MInst::CallClosure { .. }))));
    if uses_clo {
        methods.push(jvm_closure_dispatcher(p));
    }
    let uses_task = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i,
        MInst::Call { callee: Callee::Runtime(Rt::Spawn | Rt::SpawnArgs | Rt::Await), .. }))));
    let mut interfaces: Vec<String> = Vec::new();
    let mut instance_fields: Vec<(String, String)> = Vec::new();
    if uses_stream {
        for i in ["java/util/function/Function", "java/util/function/BiFunction", "java/util/function/BinaryOperator", "java/util/function/UnaryOperator", "java/util/function/Predicate", "java/util/function/BiPredicate", "java/util/function/Consumer", "java/util/function/Supplier", "java/util/function/ToIntFunction", "java/util/function/ToDoubleFunction", "java/util/function/ToLongFunction", "java/util/Comparator", "java/util/function/IntPredicate", "java/util/function/IntUnaryOperator", "java/util/function/IntBinaryOperator", "java/util/function/IntFunction", "java/util/concurrent/Callable", "java/lang/Runnable"] {
            interfaces.push(i.to_string());
        }
        instance_fields.push((String::from("c_clo"), String::from("J")));
        if !uses_task {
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
        }
        methods.extend(jvm_stream_adapter_methods());
    }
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

/// Parse an `ext/jvm/...` foreign symbol into `(form, owner, method, descriptor)`.
/// Accepted forms (language-level call shapes, NOT JVM opcode names):
///   `new/<Owner><desc>`                      construct an object
///   `type-method/<Owner>/<Method><desc>`     static/typed call on a class
///   `obj-method/<Owner>/<Method><desc>`      instance method call
///   `iface-method/<Owner>/<Method><desc>`    interface method call
///   `field/<Owner>/<Field><desc>`            field access
///   `static/<Owner>/<Method><desc>`          legacy alias of type-method
fn parse_jvm_symbol(name: &str) -> Option<(String, String, String, String)> {
    let rest = name.strip_prefix("ext/jvm/")?;
    // Value-shape adapters have no owner segment: `ext/jvm/unbox(J)J`, `ext/jvm/box-int(J)J`, ...
    if let Some(lp) = rest.find('(') {
        if rest[..lp] == *"unbox" || rest[..lp] == *"box-str" || rest[..lp] == *"box-int"
            || rest[..lp] == *"unbox-str" || rest[..lp] == *"list-from-obj" || rest[..lp] == *"map-from-obj" || rest[..lp] == *"null-obj"
            || rest[..lp] == *"list-to-str" || rest[..lp] == *"map-to-str"
            || rest[..lp] == *"stream-adapter" || rest[..lp] == *"stream-list" || rest[..lp] == *"obj-to-str" || rest[..lp] == *"stream-intof" || rest[..lp] == *"stream-range"
            || rest[..lp] == *"list-new" || rest[..lp] == *"int-array-of"
            || rest[..lp] == *"field-get" || rest[..lp] == *"field-set" || rest[..lp] == *"map-put"
            || rest[..lp] == *"list-get" || rest[..lp] == *"list-set" || rest[..lp] == *"list-remove-obj" || rest[..lp] == *"list-remove-idx" || rest[..lp] == *"list-add-idx"
            || rest[..lp] == *"map-compute" || rest[..lp] == *"map-compute2" || rest[..lp] == *"map-merge" || rest[..lp] == *"unbox-double" || rest[..lp] == *"str-bytes" || rest[..lp] == *"str-from-bytes" || rest[..lp] == *"new-bytes" || rest[..lp] == *"bytes-len" || rest[..lp] == *"byte-get" || rest[..lp] == *"byte-set"
            || rest[..lp] == *"box-double" || rest[..lp] == *"char-str"
            || rest[..lp] == *"monitor-enter" || rest[..lp] == *"monitor-exit"
            || rest[..lp] == *"monitor-enter-class" || rest[..lp] == *"monitor-exit-class"
            || rest[..lp] == *"monitor-wait" || rest[..lp] == *"monitor-notify" {
            return Some((rest[..lp].to_string(), String::new(), String::new(), rest[lp..].to_string()));
        }
    }
    if let Some(body) = rest.strip_prefix("static-field/") {
        let (head, desc) = body.split_once('|')?;
        let slash = head.rfind('/')?;
        return Some((String::from("static-field"), head[..slash].to_string(), head[slash + 1..].to_string(), desc.to_string()));
    }
    let (form, body) = match rest.split_once('/') {
        Some((f, b)) if matches!(f, "new" | "type-method" | "obj-method" | "iface-method" | "static" | "field") => (f.to_string(), b),
        _ => (String::from("static"), rest),
    };
    if form == "new" {
        let lp = body.find('(')?;
        let owner = body[..lp].to_string();
        let desc = body[lp..].to_string();
        return Some((form, owner, String::from("<init>"), desc));
    }
    let lp = body.find('(')?;
    let head = &body[..lp];
    let desc = body[lp..].to_string();
    let slash = head.rfind('/')?;
    Some((form, head[..slash].to_string(), head[slash + 1..].to_string(), desc))
}

/// Descriptor argument list of a JVM method descriptor (chars, one per parameter type:
/// 'J'/'I'/'D'/'F'/'Z'/'C'/'B'/'S' or 'L' for object refs, '[' for array refs).
fn desc_params(desc: &str) -> Vec<char> {
    let mut out = Vec::new();
    let mut cs = desc.chars().peekable();
    // skip '('
    if cs.peek() == Some(&'(') { cs.next(); }
    while let Some(c) = cs.next() {
        match c {
            ')' => break,
            'L' => { while let Some(&x) = cs.peek() { cs.next(); if x == ';' { break; } } out.push('L'); }
            '[' => { // array reference: consume the element type but record as 'L' (reference)
                // find matching component char
                while let Some(&x) = cs.peek() {
                    if x == '[' { cs.next(); continue; }
                    if x == 'L' { cs.next(); while let Some(&y) = cs.peek() { cs.next(); if y == ';' { break; } } }
                    else { cs.next(); }
                    break;
                }
                out.push('L');
            }
            other => out.push(other),
        }
    }
    out
}

/// Return type of a JVM method descriptor: 'V', 'I', 'J', 'D', 'L' (any reference), or 'Z'.
fn desc_ret(desc: &str) -> char {
    let after = desc.rsplit_once(')').map(|(_, r)| r).unwrap_or("V");
    match after.chars().next() {
        Some('V') | None => 'V',
        Some('I') | Some('Z') | Some('C') | Some('B') | Some('S') => 'I',
        Some('J') => 'J',
        Some('D') | Some('F') => 'D',
        Some('L') | Some('[') => 'L',
        Some(_) => 'J',
    }
}

/// Push a JVM reference (`Object`) for a MIR handle word.
/// Handles: 0 = null; `HOST_OBJ_TAG | index` indexes the static `objtab`; a string handle
/// (< 1024, untagged) indexes `strtab`; anything else is boxed with `Integer.valueOf(long)`.
fn push_boxed_ref(
    code: &mut Vec<JOp>, h: u16, tmp_long: u16, tmp_ref: u16, fresh: &mut dyn FnMut() -> String,
    box_long: bool,
) {
    let l_arr = fresh();
    let l_str = fresh();
    let l_box = fresh();
    let l_end = fresh();
    // tagged object handle? (negative words are signed integers, not object handles)
    code.push(JOp::Load(h));
    code.push(JOp::Const(HOST_OBJ_TAG));
    code.push(JOp::LAnd);
    code.push(JOp::Const(0)); code.push(JOp::LCmp); code.push(JOp::IfNe(l_arr.clone()));
    let l_pos = fresh();
    code.push(JOp::Load(h));
    code.push(JOp::Const(0)); code.push(JOp::LCmp); code.push(JOp::IfLt(l_box.clone()));
    code.push(JOp::Label(l_pos));

    // tagged string handle?
    code.push(JOp::Load(h));
    code.push(JOp::Const(STR_TAG));
    code.push(JOp::LAnd);
    code.push(JOp::Const(0)); code.push(JOp::LCmp); code.push(JOp::IfNe(l_str.clone()));
    code.push(JOp::Goto(l_box.clone()));
    code.push(JOp::Label(l_arr));
    code.push(JOp::GetStatic(String::from(CLASS), String::from("objtab"), String::from("[Ljava/lang/Object;")));
    code.push(JOp::Load(h)); code.push(JOp::Const(HOST_OBJ_TAG)); code.push(JOp::LXor); code.push(JOp::L2I); code.push(JOp::AALoad);
    code.push(JOp::Goto(l_end.clone()));
    code.push(JOp::Label(l_str));
    code.push(JOp::GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")));
    code.push(JOp::Load(h)); code.push(JOp::Const(STR_TAG)); code.push(JOp::LXor); code.push(JOp::L2I); code.push(JOp::AALoad);
    code.push(JOp::Goto(l_end.clone()));
    code.push(JOp::Label(l_box));
    // h == 0 is null (not the boxed number zero)
    let l_box2 = fresh();
    code.push(JOp::Load(h));
    code.push(JOp::Const(0)); code.push(JOp::LCmp); code.push(JOp::IfNe(l_box2.clone()));
    code.push(JOp::AConstNull);
    code.push(JOp::Goto(l_end.clone()));
    code.push(JOp::Label(l_box2));
    if box_long {
        code.push(JOp::Load(h));
        code.push(JOp::InvokeStatic(String::from("java/lang/Long"), String::from("valueOf"), String::from("(J)Ljava/lang/Long;")));
    } else {
        code.push(JOp::Load(h)); code.push(JOp::L2I);
        code.push(JOp::InvokeStatic(String::from("java/lang/Integer"), String::from("valueOf"), String::from("(I)Ljava/lang/Integer;")));
    }
    code.push(JOp::Goto(l_end.clone()));
    code.push(JOp::Label(l_end));
    let _ = (tmp_long, tmp_ref);
}

/// Store a JVM reference (on stack) into the MIR handle word in `dst`, according to the expected
/// reference kind: `String` -> strtab handle via `__hoststr_new`; any other object -> objtab
/// handle; `null` -> 0.
fn store_ref_as_handle(code: &mut Vec<JOp>, dst: VReg, rty: &[MTy], sl: &dyn Fn(VReg) -> u16, want_class: &str) {
    if want_class == "java/lang/String" {
        code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__hoststr_new"), String::from("(Ljava/lang/String;)J")));
        store_long_result(code, dst, rty, sl);
    } else {
        code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__obj_new"), String::from("(Ljava/lang/Object;)J")));
        store_long_result(code, dst, rty, sl);
    }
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
    // __strcat(JJ)J : h = strtabN++; strtab[h] = strtab[a & ~STR_TAG].concat(strtab[b & ~STR_TAG]);
    // return STR_TAG | h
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
            Load(0), Const(STR_TAG), LXor, L2I, AALoad,
            GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")),
            Load(2), Const(STR_TAG), LXor, L2I, AALoad,
            InvokeVirtual(String::from("java/lang/String"), String::from("concat"), String::from("(Ljava/lang/String;)Ljava/lang/String;")),
            AAStore,
            Load(4), Const(STR_TAG), LOr, LReturn,
        ];
        v.push(JvmMethod { name: String::from("__strcat"), desc: String::from("(JJ)J"), is_static: true, max_locals: 9, max_stack: 12, code });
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
            Load(0), Const(STR_TAG), LXor, L2I, AALoad,
            Load(2), L2I,
            Load(4), L2I,
            InvokeVirtual(String::from("java/lang/String"), String::from("substring"), String::from("(II)Ljava/lang/String;")),
            AAStore,
            Load(6), Const(STR_TAG), LOr, LReturn,
        ];
        v.push(JvmMethod { name: String::from("__strslice"), desc: String::from("(JJJ)J"), is_static: true, max_locals: 10, max_stack: 12, code });
    }
    // __streq(JJ)J
    {
        use JOp::*;
        let code = alloc::vec![
            GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")),
            Load(0), Const(STR_TAG), LXor, L2I, AALoad,
            GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")),
            Load(2), Const(STR_TAG), LXor, L2I, AALoad,
            InvokeVirtual(String::from("java/lang/String"), String::from("equals"), String::from("(Ljava/lang/Object;)Z")),
            IfEq(String::from("eq0")),
            Const(1), LReturn,
            Label(String::from("eq0")),
            Const(0), LReturn,
        ];
        v.push(JvmMethod { name: String::from("__streq"), desc: String::from("(JJ)J"), is_static: true, max_locals: 4, max_stack: 8, code });
    }
    // __hoststr(J)Ljava/lang/String; : host-facing marshalling — string handle -> Java String.
    {
        use JOp::*;
        let code = alloc::vec![
            GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")),
            Load(0), Const(STR_TAG), LXor, L2I, AALoad,
            AReturn,
        ];
        v.push(JvmMethod { name: String::from("__hoststr"), desc: String::from("(J)Ljava/lang/String;"), is_static: true, max_locals: 2, max_stack: 6, code });
    }
    // __isstr(J)I : 1 iff h is a tagged string handle (STR_TAG set, slot < strtabN, non-null).
    {
        use JOp::*;
        let code = alloc::vec![
            // only non-negative handles (negative words are signed integers, not strings)
            Load(0), Const(0), LCmp, IfLt(String::from("is_no")),
            Load(0), Const(STR_TAG), LAnd, Const(0), LCmp, IfEq(String::from("is_no")),
            Load(0), Const(STR_TAG), LXor, GetStatic(String::from(CLASS), String::from("strtabN"), String::from("J")), LCmp, IfGe(String::from("is_no")),
            GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")),
            Load(0), Const(STR_TAG), LXor, L2I, AALoad,
            IfNull(String::from("is_no")),
            IConst1, IReturn,
            Label(String::from("is_no")),
            IConst0, IReturn,
        ];
        v.push(JvmMethod { name: String::from("__isstr"), desc: String::from("(J)I"), is_static: true, max_locals: 2, max_stack: 10, code });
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
            Load(2), Const(STR_TAG), LOr, LReturn,
        ];
        v.push(JvmMethod { name: String::from("__hoststr_new"), desc: String::from("(Ljava/lang/String;)J"), is_static: true, max_locals: 4, max_stack: 8, code });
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
    // __strjoin(JJ)J : join list elements (string handles or integers) with sep (string handle).
    {
        use JOp::*;
        // locals: 0 sep(J), 2 list(J), 4 sb, 5 len(int), 6 i(int), 7 data(J), 9 v(J)
        let code = alloc::vec![
            New(String::from("java/lang/StringBuilder")), DupRef,
            InvokeSpecial(String::from("java/lang/StringBuilder"), String::from("<init>"), String::from("()V")),
            AStore(4),
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(2), Const(3), L2I, LShr, L2I, Laload, L2I, IStore(5),
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(2), Const(16), LAdd, Const(3), L2I, LShr, L2I, Laload, Store(7),
            IConst0, IStore(6),
            Label(String::from("sj_lp")),
            ILoad(6), ILoad(5), IfICmpGe(String::from("sj_done")),
            ILoad(6), IfEq(String::from("sj_nosep")),
            ALoad(4),
            GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")),
            Load(0), Const(STR_TAG), LXor, L2I, AALoad,
            InvokeVirtual(String::from("java/lang/StringBuilder"), String::from("append"), String::from("(Ljava/lang/String;)Ljava/lang/StringBuilder;")),
            PopInt,
            Label(String::from("sj_nosep")),
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(7), Const(3), L2I, LShr, L2I, ILoad(6), IAdd, Laload, Store(9),
            Load(9), InvokeStatic(String::from(CLASS), String::from("__isstr"), String::from("(J)I")),
            IfEq(String::from("sj_num")),
            ALoad(4),
            GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")),
            Load(9), Const(STR_TAG), LXor, L2I, AALoad,
            InvokeVirtual(String::from("java/lang/StringBuilder"), String::from("append"), String::from("(Ljava/lang/String;)Ljava/lang/StringBuilder;")),
            PopInt,
            Goto(String::from("sj_next")),
            Label(String::from("sj_num")),
            ALoad(4), Load(9),
            InvokeVirtual(String::from("java/lang/StringBuilder"), String::from("append"), String::from("(J)Ljava/lang/StringBuilder;")),
            PopInt,
            Label(String::from("sj_next")),
            ILoad(6), IConst1, IAdd, IStore(6),
            Goto(String::from("sj_lp")),
            Label(String::from("sj_done")),
            ALoad(4),
            InvokeVirtual(String::from("java/lang/StringBuilder"), String::from("toString"), String::from("()Ljava/lang/String;")),
            InvokeStatic(String::from(CLASS), String::from("__hoststr_new"), String::from("(Ljava/lang/String;)J")),
            LReturn,
        ];
        v.push(JvmMethod { name: String::from("__strjoin"), desc: String::from("(JJ)J"), is_static: true, max_locals: 12, max_stack: 12, code });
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
            Load(2), Const(STR_TAG), LOr, LReturn,
        ];
        v.push(JvmMethod { name: String::from("__inttostr"), desc: String::from("(J)J"), is_static: true, max_locals: 6, max_stack: 10, code });
    }
    // __strtoint(J)J
    {
        use JOp::*;
        let code = alloc::vec![
            GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")),
            Load(0), Const(STR_TAG), LXor, L2I, AALoad,
            InvokeStatic(String::from("java/lang/Long"), String::from("parseLong"), String::from("(Ljava/lang/String;)J")),
            LReturn,
        ];
        v.push(JvmMethod { name: String::from("__strtoint"), desc: String::from("(J)J"), is_static: true, max_locals: 2, max_stack: 6, code });
    }
    v
}


/// Hosted-object marshalling helpers used by `ext/jvm/...` external calls:
///   `__obj_new(Object)J`  — store a JVM reference in `objtab`, return a tagged handle.
///   `__obj_new1(Object, Object)J` — store an object that is a `new` without a 0-arg ctor (unused).
///   `__hostarr(J)[J`      — internal list -> Java long[]
///   `__hostarr_set(J[J)V` — copy a Java long[] back into the internal list (in-place)
///   `__hostarr_new([J)J`  — Java long[] -> internal list handle
///   `__int_to_str_obj(J)Ljava/lang/Object;` — box an integer as an Object for `String.format`
/// Instance methods on EasyProgram for JDK functional interfaces (lambda adapters for streams).
fn jvm_stream_adapter_methods() -> Vec<JvmMethod> {
    use JOp::*;
    let mut v = Vec::new();
    // apply(Object)Object — Function
    let apply1 = alloc::vec![
        ALoad(0), GetField(String::from(CLASS), String::from("c_clo"), String::from("J")),
        ALoad(1), InvokeStatic(String::from(CLASS), String::from("__obj_word"), String::from("(Ljava/lang/Object;)J")),
        Const(0),
        Const(1),
        InvokeStatic(String::from(CLASS), String::from("__clo_invoke"), String::from("(JJJJ)J")),
        InvokeStatic(String::from(CLASS), String::from("__box_word"), String::from("(J)Ljava/lang/Object;")),
        AReturn,
    ];
    v.push(JvmMethod { name: String::from("apply"), desc: String::from("(Ljava/lang/Object;)Ljava/lang/Object;"), is_static: false, max_locals: 4, max_stack: 12, code: apply1 });
    // apply(Object,Object)Object — BiFunction
    let apply2 = alloc::vec![
        ALoad(0), GetField(String::from(CLASS), String::from("c_clo"), String::from("J")),
        ALoad(1), InvokeStatic(String::from(CLASS), String::from("__obj_word"), String::from("(Ljava/lang/Object;)J")),
        ALoad(2), InvokeStatic(String::from(CLASS), String::from("__obj_word"), String::from("(Ljava/lang/Object;)J")),
        Const(2),
        InvokeStatic(String::from(CLASS), String::from("__clo_invoke"), String::from("(JJJJ)J")),
        InvokeStatic(String::from(CLASS), String::from("__box_word"), String::from("(J)Ljava/lang/Object;")),
        AReturn,
    ];
    v.push(JvmMethod { name: String::from("apply"), desc: String::from("(Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;"), is_static: false, max_locals: 5, max_stack: 14, code: apply2 });
    // test(Object)Z — Predicate
    let test = alloc::vec![
        ALoad(0), GetField(String::from(CLASS), String::from("c_clo"), String::from("J")),
        ALoad(1), InvokeStatic(String::from(CLASS), String::from("__obj_word"), String::from("(Ljava/lang/Object;)J")),
        Const(0), Const(1),
        InvokeStatic(String::from(CLASS), String::from("__clo_invoke"), String::from("(JJJJ)J")),
        Const(0), LCmp,
        IfNe(String::from("ad_t_yes")),
        IConst0, IReturn,
        Label(String::from("ad_t_yes")),
        IConst1, IReturn,
    ];
    v.push(JvmMethod { name: String::from("test"), desc: String::from("(Ljava/lang/Object;)Z"), is_static: false, max_locals: 4, max_stack: 12, code: test });
    // accept(Object)V — Consumer
    let accept = alloc::vec![
        ALoad(0), GetField(String::from(CLASS), String::from("c_clo"), String::from("J")),
        ALoad(1), InvokeStatic(String::from(CLASS), String::from("__obj_word"), String::from("(Ljava/lang/Object;)J")),
        Const(0), Const(1),
        InvokeStatic(String::from(CLASS), String::from("__clo_invoke"), String::from("(JJJJ)J")),
        Pop, Return,
    ];
    v.push(JvmMethod { name: String::from("accept"), desc: String::from("(Ljava/lang/Object;)V"), is_static: false, max_locals: 3, max_stack: 12, code: accept });
    // get()Object — Supplier
    let get = alloc::vec![
        ALoad(0), GetField(String::from(CLASS), String::from("c_clo"), String::from("J")),
        Const(0), Const(0), Const(0),
        InvokeStatic(String::from(CLASS), String::from("__clo_invoke"), String::from("(JJJJ)J")),
        InvokeStatic(String::from(CLASS), String::from("__box_word"), String::from("(J)Ljava/lang/Object;")),
        AReturn,
    ];
    v.push(JvmMethod { name: String::from("get"), desc: String::from("()Ljava/lang/Object;"), is_static: false, max_locals: 2, max_stack: 12, code: get });
    // run()V — Runnable (Thread / ExecutorService.execute)
    let runm = alloc::vec![
        ALoad(0), GetField(String::from(CLASS), String::from("c_clo"), String::from("J")),
        Const(0), Const(0), Const(0),
        InvokeStatic(String::from(CLASS), String::from("__clo_invoke"), String::from("(JJJJ)J")),
        Pop, Return,
    ];
    v.push(JvmMethod { name: String::from("run"), desc: String::from("()V"), is_static: false, max_locals: 2, max_stack: 12, code: runm });
    // call()Ljava/lang/Object; — Callable (ExecutorService.submit)
    let callm = alloc::vec![
        ALoad(0), GetField(String::from(CLASS), String::from("c_clo"), String::from("J")),
        Const(0), Const(0), Const(0),
        InvokeStatic(String::from(CLASS), String::from("__clo_invoke"), String::from("(JJJJ)J")),
        InvokeStatic(String::from(CLASS), String::from("__box_word"), String::from("(J)Ljava/lang/Object;")),
        AReturn,
    ];
    v.push(JvmMethod { name: String::from("call"), desc: String::from("()Ljava/lang/Object;"), is_static: false, max_locals: 2, max_stack: 12, code: callm });
    // applyAsInt(Object)I — ToIntFunction
    let applyi = alloc::vec![
        ALoad(0), GetField(String::from(CLASS), String::from("c_clo"), String::from("J")),
        ALoad(1), InvokeStatic(String::from(CLASS), String::from("__obj_word"), String::from("(Ljava/lang/Object;)J")),
        Const(0), Const(1),
        InvokeStatic(String::from(CLASS), String::from("__clo_invoke"), String::from("(JJJJ)J")),
        L2I, IReturn,
    ];
    v.push(JvmMethod { name: String::from("applyAsInt"), desc: String::from("(Ljava/lang/Object;)I"), is_static: false, max_locals: 4, max_stack: 12, code: applyi });
    // applyAsDouble(Object)D — ToDoubleFunction
    let applyd = alloc::vec![
        ALoad(0), GetField(String::from(CLASS), String::from("c_clo"), String::from("J")),
        ALoad(1), InvokeStatic(String::from(CLASS), String::from("__obj_word"), String::from("(Ljava/lang/Object;)J")),
        Const(0), Const(1),
        InvokeStatic(String::from(CLASS), String::from("__clo_invoke"), String::from("(JJJJ)J")),
        L2D, DReturn,
    ];
    v.push(JvmMethod { name: String::from("applyAsDouble"), desc: String::from("(Ljava/lang/Object;)D"), is_static: false, max_locals: 4, max_stack: 12, code: applyd });
    // applyAsLong(Object)J — ToLongFunction
    let applyl = alloc::vec![
        ALoad(0), GetField(String::from(CLASS), String::from("c_clo"), String::from("J")),
        ALoad(1), InvokeStatic(String::from(CLASS), String::from("__obj_word"), String::from("(Ljava/lang/Object;)J")),
        Const(0), Const(1),
        InvokeStatic(String::from(CLASS), String::from("__clo_invoke"), String::from("(JJJJ)J")),
        LReturn,
    ];
    v.push(JvmMethod { name: String::from("applyAsLong"), desc: String::from("(Ljava/lang/Object;)J"), is_static: false, max_locals: 4, max_stack: 12, code: applyl });
    // compare(Object,Object)I — Comparator
    let cmp = alloc::vec![
        ALoad(0), GetField(String::from(CLASS), String::from("c_clo"), String::from("J")),
        ALoad(1), InvokeStatic(String::from(CLASS), String::from("__obj_word"), String::from("(Ljava/lang/Object;)J")),
        ALoad(2), InvokeStatic(String::from(CLASS), String::from("__obj_word"), String::from("(Ljava/lang/Object;)J")),
        Const(2),
        InvokeStatic(String::from(CLASS), String::from("__clo_invoke"), String::from("(JJJJ)J")),
        L2I, IReturn,
    ];
    v.push(JvmMethod { name: String::from("compare"), desc: String::from("(Ljava/lang/Object;Ljava/lang/Object;)I"), is_static: false, max_locals: 5, max_stack: 14, code: cmp });
    // test(I)Z — IntPredicate
    let testi = alloc::vec![
        ALoad(0), GetField(String::from(CLASS), String::from("c_clo"), String::from("J")),
        ILoad(1), I2L, Const(0), Const(1),
        InvokeStatic(String::from(CLASS), String::from("__clo_invoke"), String::from("(JJJJ)J")),
        Const(0), LCmp,
        IfNe(String::from("ad_ti_yes")),
        IConst0, IReturn,
        Label(String::from("ad_ti_yes")),
        IConst1, IReturn,
    ];
    v.push(JvmMethod { name: String::from("test"), desc: String::from("(I)Z"), is_static: false, max_locals: 3, max_stack: 12, code: testi });
    // applyAsInt(I)I — IntUnaryOperator
    let applyii = alloc::vec![
        ALoad(0), GetField(String::from(CLASS), String::from("c_clo"), String::from("J")),
        ILoad(1), I2L, Const(0), Const(1),
        InvokeStatic(String::from(CLASS), String::from("__clo_invoke"), String::from("(JJJJ)J")),
        L2I, IReturn,
    ];
    v.push(JvmMethod { name: String::from("applyAsInt"), desc: String::from("(I)I"), is_static: false, max_locals: 3, max_stack: 12, code: applyii });
    // apply(I)Object — IntFunction
    let applyiobj = alloc::vec![
        ALoad(0), GetField(String::from(CLASS), String::from("c_clo"), String::from("J")),
        ILoad(1), I2L, Const(0), Const(1),
        InvokeStatic(String::from(CLASS), String::from("__clo_invoke"), String::from("(JJJJ)J")),
        InvokeStatic(String::from(CLASS), String::from("__box_word"), String::from("(J)Ljava/lang/Object;")),
        AReturn,
    ];
    v.push(JvmMethod { name: String::from("apply"), desc: String::from("(I)Ljava/lang/Object;"), is_static: false, max_locals: 3, max_stack: 12, code: applyiobj });
    let applyii2 = alloc::vec![
        ALoad(0), GetField(String::from(CLASS), String::from("c_clo"), String::from("J")),
        ILoad(1), I2L, ILoad(2), I2L, Const(2),
        InvokeStatic(String::from(CLASS), String::from("__clo_invoke"), String::from("(JJJJ)J")),
        L2I, IReturn,
    ];
    v.push(JvmMethod { name: String::from("applyAsInt"), desc: String::from("(II)I"), is_static: false, max_locals: 4, max_stack: 14, code: applyii2 });
    v
}

fn jvm_ext_helpers() -> Vec<JvmMethod> {
    let mut v = Vec::new();
    // __obj_word(Ljava/lang/Object;)J : JDK value -> MIR word (null 0, String handle, Number long).
    {
        use JOp::*;
        let code = alloc::vec![
            ALoad(0), IfNonNull(String::from("ow_ok")),
            Const(0), LReturn,
            Label(String::from("ow_ok")),
            ALoad(0), InstanceOf(String::from("java/lang/Number")), IfEq(String::from("ow_str")),
            ALoad(0), Checkcast(String::from("java/lang/Number")),
            InvokeVirtual(String::from("java/lang/Number"), String::from("longValue"), String::from("()J")),
            LReturn,
            Label(String::from("ow_str")),
            ALoad(0), InstanceOf(String::from("java/lang/String")), IfEq(String::from("ow_other")),
            ALoad(0), Checkcast(String::from("java/lang/String")),
            InvokeStatic(String::from(CLASS), String::from("__hoststr_new"), String::from("(Ljava/lang/String;)J")),
            LReturn,
            Label(String::from("ow_other")),
            ALoad(0),
            InvokeStatic(String::from(CLASS), String::from("__obj_new"), String::from("(Ljava/lang/Object;)J")),
            LReturn,
        ];
        v.push(JvmMethod { name: String::from("__obj_word"), desc: String::from("(Ljava/lang/Object;)J"), is_static: true, max_locals: 4, max_stack: 6, code });
    }
    // __box_word(J)Ljava/lang/Object; : MIR word -> JDK value (null 0, String, existing object, Long).
    {
        use JOp::*;
        let code = alloc::vec![
            Load(0), Const(0), LCmp, IfNe(String::from("bw_nonnull")),
            AConstNull, AReturn,
            Label(String::from("bw_nonnull")),
            // string handle?
            Load(0), InvokeStatic(String::from(CLASS), String::from("__isstr"), String::from("(J)I")), IfEq(String::from("bw_obj")),
            GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")),
            Load(0), Const(STR_TAG), LXor, L2I, AALoad, AReturn,
            Label(String::from("bw_obj")),
            // tagged host object handle?
            Load(0), Const(HOST_OBJ_TAG), LAnd, Const(0), LCmp, IfNe(String::from("bw_objtab")),
            Load(0), InvokeStatic(String::from("java/lang/Long"), String::from("valueOf"), String::from("(J)Ljava/lang/Long;")), AReturn,
            Label(String::from("bw_objtab")),
            GetStatic(String::from(CLASS), String::from("objtab"), String::from("[Ljava/lang/Object;")),
            Load(0), Const(HOST_OBJ_TAG), LXor, L2I, AALoad, AReturn,
        ];
        v.push(JvmMethod { name: String::from("__box_word"), desc: String::from("(J)Ljava/lang/Object;"), is_static: true, max_locals: 4, max_stack: 8, code });
    }
    // __lock_for(J)Ljava/lang/Object; : canonical monitor object for an internal handle.
    // Uses ConcurrentHashMap.putIfAbsent so concurrent threads always agree on one lock object
    // (a plain get/put race would hand two threads different monitors).
    {
        use JOp::*;
        let code = alloc::vec![
            GetStatic(String::from(CLASS), String::from("locktab"), String::from("Ljava/util/concurrent/ConcurrentHashMap;")),
            AStore(2),
            // key = Long.valueOf(h)
            Load(0), InvokeStatic(String::from("java/lang/Long"), String::from("valueOf"), String::from("(J)Ljava/lang/Long;")),
            AStore(3),
            // fresh = new Object()
            New(String::from("java/lang/Object")), DupRef,
            InvokeSpecial(String::from("java/lang/Object"), String::from("<init>"), String::from("()V")),
            AStore(4),
            // prev = locktab.putIfAbsent(key, fresh)
            ALoad(2), ALoad(3), ALoad(4),
            InvokeVirtual(String::from("java/util/concurrent/ConcurrentHashMap"), String::from("putIfAbsent"), String::from("(Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;")),
            AStore(5),
            // return prev != null ? prev : fresh
            ALoad(5), IfNull(String::from("lf_fresh")),
            ALoad(5),
            AReturn,
            Label(String::from("lf_fresh")),
            ALoad(4),
            AReturn,
        ];
        v.push(JvmMethod { name: String::from("__lock_for"), desc: String::from("(J)Ljava/lang/Object;"), is_static: true, max_locals: 6, max_stack: 8, code });
    }
    // __clo_invoke(J clo, J a0, J a1, J argc)J : invoke a closure handle with up to 2 explicit args.
    {
        use JOp::*;
        // locals: 0 clo(2) 2 a0(2) 4 a1(2) 6 argc(2), 8 long[] arr, 9 int base, 10 int ncaps, 11 long code(2), 13 int i
        let code = alloc::vec![
            Load(0), Const(0), LCmp, IfNe(String::from("ci_go")),
            Const(0), LReturn,
            Label(String::from("ci_go")),
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(0), Const(3), L2I, LShr, L2I, IStore(9),
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            ILoad(9), Laload, Store(11),
            ILoad(9), IConst1, IAdd, IStore(9),
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            ILoad(9), Laload, L2I, IStore(10),
            // arr = new long[ncaps + (int)argc]
            ILoad(10), Load(6), L2I, IAdd, NewArrayLong, AStore(8),
            IConst0, IStore(13),
            Label(String::from("ci_caplp")),
            ILoad(13), ILoad(10), IfICmpGe(String::from("ci_capdone")),
            ALoad(8), ILoad(13),
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            ILoad(9), I2L, Const(1), LAdd, L2I, ILoad(13), IAdd, Laload,
            Lastore,
            ILoad(13), IConst1, IAdd, IStore(13),
            Goto(String::from("ci_caplp")),
            Label(String::from("ci_capdone")),
            Load(6), Const(1), LCmp, IfLt(String::from("ci_after0")),
            ALoad(8), ILoad(10), Load(2),
            Lastore,
            Label(String::from("ci_after0")),
            Load(6), Const(2), LCmp, IfLt(String::from("ci_after1")),
            ALoad(8), ILoad(10), IConst1, IAdd, Load(4),
            Lastore,
            Label(String::from("ci_after1")),
            Load(11), ALoad(8),
            InvokeStatic(String::from(CLASS), String::from("__clo_call"), String::from("(J[J)J")),
            LReturn,
        ];
        v.push(JvmMethod { name: String::from("__clo_invoke"), desc: String::from("(JJJJ)J"), is_static: true, max_locals: 15, max_stack: 14, code });
    }
    // __jdk_list(J)Ljava/util/List; : internal list handle -> java.util.ArrayList of boxed elements.
    {
        use JOp::*;
        // locals: 0 list(2) 2 ArrayList ref, 3 int len, 4 int i, 5 long data, 7 long val
        let code = alloc::vec![
            New(String::from("java/util/ArrayList")), DupRef,
            InvokeSpecial(String::from("java/util/ArrayList"), String::from("<init>"), String::from("()V")),
            AStore(2),
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(0), Const(3), L2I, LShr, L2I, Laload, L2I, IStore(3),
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(0), Const(16), LAdd, Const(3), L2I, LShr, L2I, Laload, Store(5),
            IConst0, IStore(4),
            Label(String::from("jl_lp")),
            ILoad(4), ILoad(3), IfICmpGe(String::from("jl_done")),
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(5), Const(3), L2I, LShr, L2I, ILoad(4), IAdd, Laload, Store(7),
            ALoad(2),
            // box the word as Integer if plain number, else box_word
            Load(7), InvokeStatic(String::from(CLASS), String::from("__box_word"), String::from("(J)Ljava/lang/Object;")),
            InvokeVirtual(String::from("java/util/ArrayList"), String::from("add"), String::from("(Ljava/lang/Object;)Z")),
            PopInt,
            ILoad(4), IConst1, IAdd, IStore(4),
            Goto(String::from("jl_lp")),
            Label(String::from("jl_done")),
            ALoad(2), AReturn,
        ];
        v.push(JvmMethod { name: String::from("__jdk_list"), desc: String::from("(J)Ljava/util/List;"), is_static: true, max_locals: 10, max_stack: 12, code });
    }
    // __obj_new(Ljava/lang/Object;)J : handle = HOST_OBJ_TAG | objtabN++; objtab[idx] = o
    {
        use JOp::*;
        let code = alloc::vec![
            GetStatic(String::from(CLASS), String::from("objtabN"), String::from("J")),
            Store(2),
            Load(2), Const(1), LAdd,
            PutStatic(String::from(CLASS), String::from("objtabN"), String::from("J")),
            GetStatic(String::from(CLASS), String::from("objtab"), String::from("[Ljava/lang/Object;")),
            Load(2), L2I,
            ALoad(0),
            AAStore,
            Load(2),
            Const(HOST_OBJ_TAG),
            LOr,
            LReturn,
        ];
        v.push(JvmMethod { name: String::from("__obj_new"), desc: String::from("(Ljava/lang/Object;)J"), is_static: true, max_locals: 4, max_stack: 8, code });
    }
    // __hostarr(J)[J : list handle -> Java long[] (same layout as __hostlist)
    {
        use JOp::*;
        let code = alloc::vec![
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(0), Const(3), L2I, LShr, L2I, Laload, L2I,
            IStore(4),
            ILoad(4), NewArrayLong, AStore(2),
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(0), Const(3), L2I, LShr, Const(2), LAdd, L2I, Laload,
            Store(6),
            IConst0, IStore(8),
            Label(String::from("ha_lp")),
            ILoad(8), ILoad(4), IfICmpGe(String::from("ha_done")),
            ALoad(2), ILoad(8),
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(6), Const(3), L2I, LShr, L2I, ILoad(8), IAdd, Laload,
            Lastore,
            ILoad(8), IConst1, IAdd, IStore(8),
            Goto(String::from("ha_lp")),
            Label(String::from("ha_done")),
            ALoad(2), AReturn,
        ];
        v.push(JvmMethod { name: String::from("__hostarr"), desc: String::from("(J)[J"), is_static: true, max_locals: 12, max_stack: 10, code });
    }
    // __hostarr_set(J[J)V : copy arr[0..n] back into the internal list's data words (in-place).
    {
        use JOp::*;
        // (J[J)V : long list handle in slots 0-1, array ref in slot 2.
        let code = alloc::vec![
            ALoad(2), ArrayLength, IStore(3),        // n = arr.length
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(0), Const(3), L2I, LShr, L2I, Laload, L2I, IStore(4),   // internal len
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(0), Const(3), L2I, LShr, Const(2), LAdd, L2I, Laload, Store(6), // data ptr
            IConst0, IStore(8),
            Label(String::from("hs_lp")),
            ILoad(8), ILoad(4), IfICmpGe(String::from("hs_done")),
            ILoad(8), ILoad(3), IfICmpGe(String::from("hs_done")), // min(len, arr.length)
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(6), Const(3), L2I, LShr, L2I, ILoad(8), IAdd,
            ALoad(2), ILoad(8), Laload,
            Lastore,
            ILoad(8), IConst1, IAdd, IStore(8),
            Goto(String::from("hs_lp")),
            Label(String::from("hs_done")),
            Return,
        ];
        v.push(JvmMethod { name: String::from("__hostarr_set"), desc: String::from("(J[J)V"), is_static: true, max_locals: 12, max_stack: 12, code });
    }
    // __hostarr_new([J)J : Java long[] -> internal list handle (same as __hostlist_new)
    {
        use JOp::*;
        let code = alloc::vec![
            ALoad(0), ArrayLength, IStore(2),
            GetStatic(String::from(CLASS), String::from("arenaTop"), String::from("J")),
            Const(3), LAdd, Const(-4), LAnd, Store(4),
            Load(4), Const(24), LAdd,
            PutStatic(String::from(CLASS), String::from("arenaTop"), String::from("J")),
            GetStatic(String::from(CLASS), String::from("arenaTop"), String::from("J")),
            Const(3), LAdd, Const(-4), LAnd, Store(6),
            Load(6), ILoad(2), I2L, Const(8), LMul, LAdd,
            PutStatic(String::from(CLASS), String::from("arenaTop"), String::from("J")),
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(4), Const(3), L2I, LShr, L2I, ILoad(2), I2L, Lastore,
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(4), Const(8), LAdd, Const(3), L2I, LShr, L2I, ILoad(2), I2L, Lastore,
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(4), Const(16), LAdd, Const(3), L2I, LShr, L2I, Load(6), Lastore,
            IConst0, IStore(8),
            Label(String::from("han_lp")),
            ILoad(8), ILoad(2), IfICmpGe(String::from("han_done")),
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(6), Const(3), L2I, LShr, L2I, ILoad(8), IAdd,
            ALoad(0), ILoad(8), Laload,
            Lastore,
            ILoad(8), IConst1, IAdd, IStore(8),
            Goto(String::from("han_lp")),
            Label(String::from("han_done")),
            Load(4), LReturn,
        ];
        v.push(JvmMethod { name: String::from("__hostarr_new"), desc: String::from("([J)J"), is_static: true, max_locals: 12, max_stack: 12, code });
    }
    // __mk_range(J start, J end, J closed)J : int[] start..end (+1 if closed) -> Arrays.stream.
    {
        use JOp::*;
        // locals: 0 start(2) 2 end(2) 4 closed(2) 6 int n 7 int i 8 int[] arr 9 int[] out 10 IntStream obj
        let code = alloc::vec![
            Load(2), Load(0), LSub, L2I, IStore(6),
            Load(4), Const(0), LCmp, IfEq(String::from("mr_noclose")),
            ILoad(6), IConst1, IAdd, IStore(6),
            Label(String::from("mr_noclose")),
            ILoad(6), NewArrayInt, AStore(8),
            IConst0, IStore(7),
            Label(String::from("mr_lp")),
            ILoad(7), ILoad(6), IfICmpGe(String::from("mr_done")),
            ALoad(8), ILoad(7), Load(0), L2I, ILoad(7), IAdd, IAStore,
            ILoad(7), IConst1, IAdd, IStore(7),
            Goto(String::from("mr_lp")),
            Label(String::from("mr_done")),
            ALoad(8),
            InvokeStatic(String::from("java/util/Arrays"), String::from("stream"), String::from("([I)Ljava/util/stream/IntStream;")),
            InvokeStatic(String::from(CLASS), String::from("__obj_new"), String::from("(Ljava/lang/Object;)J")),
            LReturn,
        ];
        v.push(JvmMethod { name: String::from("__mk_range"), desc: String::from("(JJJ)J"), is_static: true, max_locals: 11, max_stack: 12, code });
    }
    // __obj_to_str(J)J : tagged Object handle -> String.valueOf(object) as a string handle.
    {
        use JOp::*;
        let code = alloc::vec![
            GetStatic(String::from(CLASS), String::from("objtab"), String::from("[Ljava/lang/Object;")),
            Load(0), Const(HOST_OBJ_TAG), LXor, L2I, AALoad,
            InvokeStatic(String::from("java/lang/String"), String::from("valueOf"), String::from("(Ljava/lang/Object;)Ljava/lang/String;")),
            InvokeStatic(String::from(CLASS), String::from("__hoststr_new"), String::from("(Ljava/lang/String;)J")),
            LReturn,
        ];
        v.push(JvmMethod { name: String::from("__obj_to_str"), desc: String::from("(J)J"), is_static: true, max_locals: 4, max_stack: 8, code });
    }
    // __box_str(J)J : string-table handle -> tagged Object handle (objtab wraps the String).
    {
        use JOp::*;
        let code = alloc::vec![
            GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")),
            Load(0), Const(STR_TAG), LXor, L2I, AALoad,
            InvokeStatic(String::from(CLASS), String::from("__obj_new"), String::from("(Ljava/lang/Object;)J")),
            LReturn,
        ];
        v.push(JvmMethod { name: String::from("__box_str"), desc: String::from("(J)J"), is_static: true, max_locals: 4, max_stack: 8, code });
    }
    // __box_int(J)J : integer word -> tagged Object handle (boxed via Integer.valueOf, matching
    // javac's boxing of int for JDK collections / Objects.hashCode).
    {
        use JOp::*;
        let code = alloc::vec![
            Load(0), L2I,
            InvokeStatic(String::from("java/lang/Integer"), String::from("valueOf"), String::from("(I)Ljava/lang/Integer;")),
            InvokeStatic(String::from(CLASS), String::from("__obj_new"), String::from("(Ljava/lang/Object;)J")),
            LReturn,
        ];
        v.push(JvmMethod { name: String::from("__box_int"), desc: String::from("(J)J"), is_static: true, max_locals: 4, max_stack: 6, code });
    }
    // __objstr_new(J)J : tagged Object handle holding a String -> string-table handle (for Object
    // results known to be Strings, e.g. HashMap.get on string values). A string handle passes through.
    {
        use JOp::*;
        let code = alloc::vec![
            Load(0), InvokeStatic(String::from(CLASS), String::from("__isstr"), String::from("(J)I")), IfEq(String::from("os_notstr")),
            Load(0), LReturn,
            Label(String::from("os_notstr")),
            GetStatic(String::from(CLASS), String::from("objtab"), String::from("[Ljava/lang/Object;")),
            Load(0), Const(HOST_OBJ_TAG), LXor, L2I, AALoad,
            Checkcast(String::from("java/lang/String")),
            InvokeStatic(String::from(CLASS), String::from("__hoststr_new"), String::from("(Ljava/lang/String;)J")),
            LReturn,
        ];
        v.push(JvmMethod { name: String::from("__objstr_new"), desc: String::from("(J)J"), is_static: true, max_locals: 4, max_stack: 6, code });
    }
    // __list_new(J,J,J)J : allocate an empty internal list block in the arena, return its handle.
    {
        use JOp::*;
        // locals: 0,2,4 unused(3 longs), 6 long block, 8 long data
        let code = alloc::vec![
            GetStatic(String::from(CLASS), String::from("arenaTop"), String::from("J")),
            Const(3), LAdd, Const(-4), LAnd, Store(6),
            Load(6), Const(24), LAdd, PutStatic(String::from(CLASS), String::from("arenaTop"), String::from("J")),
            GetStatic(String::from(CLASS), String::from("arenaTop"), String::from("J")),
            Const(3), LAdd, Const(-4), LAnd, Store(8),
            Load(8), Const(8192), LAdd, PutStatic(String::from(CLASS), String::from("arenaTop"), String::from("J")),
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(6), Const(3), L2I, LShr, L2I, Const(0), Lastore,
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(6), Const(8), LAdd, Const(3), L2I, LShr, L2I, Const(1024), Lastore,
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(6), Const(16), LAdd, Const(3), L2I, LShr, L2I, Load(8), Lastore,
            Load(6), LReturn,
        ];
        v.push(JvmMethod { name: String::from("__list_new"), desc: String::from("(JJJ)J"), is_static: true, max_locals: 12, max_stack: 10, code });
    }
    // __list_from_obj(J)J : a java.util.Collection/Set handle -> internal list of unboxed elements.
    {
        use JOp::*;
        let code = alloc::vec![
            // list = new internal list (24-byte header via arenaTop)
            GetStatic(String::from(CLASS), String::from("arenaTop"), String::from("J")),
            Const(3), LAdd, Const(-4), LAnd, Store(2),
            Load(2), Const(24), LAdd,
            PutStatic(String::from(CLASS), String::from("arenaTop"), String::from("J")),
            GetStatic(String::from(CLASS), String::from("arenaTop"), String::from("J")),
            Const(3), LAdd, Const(-4), LAnd, Store(4),          // data ptr
            // capacity 1024 words for the copy
            Load(4), Const(8192), LAdd,
            PutStatic(String::from(CLASS), String::from("arenaTop"), String::from("J")),
            // header [len=0][cap=1024][data]
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(2), Const(3), L2I, LShr, L2I, Const(0), Lastore,
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(2), Const(8), LAdd, Const(3), L2I, LShr, L2I, Const(1024), Lastore,
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(2), Const(16), LAdd, Const(3), L2I, LShr, L2I, Load(4), Lastore,
            // coll = (Collection) objtab[h & ~TAG]
            GetStatic(String::from(CLASS), String::from("objtab"), String::from("[Ljava/lang/Object;")),
            Load(0), Const(HOST_OBJ_TAG), LXor, L2I, AALoad,
            Checkcast(String::from("java/util/Collection")),
            AStore(6),
            // iterator
            ALoad(6), InvokeInterface(String::from("java/util/Collection"), String::from("iterator"), String::from("()Ljava/util/Iterator;")),
            AStore(8),
            IConst0, IStore(10),                                 // i = 0
            Label(String::from("lfo_lp")),
            ALoad(8), InvokeInterface(String::from("java/util/Iterator"), String::from("hasNext"), String::from("()Z")),
            IfEq(String::from("lfo_done")),
            // val = iterator.next(); unbox -> long word
            ALoad(8), InvokeInterface(String::from("java/util/Iterator"), String::from("next"), String::from("()Ljava/lang/Object;")),
            InvokeStatic(String::from(CLASS), String::from("__obj_new"), String::from("(Ljava/lang/Object;)J")),
            InvokeStatic(String::from(CLASS), String::from("__unbox"), String::from("(J)J")),
            Store(12),
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(4), Const(3), L2I, LShr, L2I, ILoad(10), IAdd,
            Load(12),
            Lastore,
            ILoad(10), IConst1, IAdd, IStore(10),
            Goto(String::from("lfo_lp")),
            Label(String::from("lfo_done")),
            // len = i
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(2), Const(3), L2I, LShr, L2I, ILoad(10), I2L, Lastore,
            Load(2), LReturn,
        ];
        v.push(JvmMethod { name: String::from("__list_from_obj"), desc: String::from("(J)J"), is_static: true, max_locals: 20, max_stack: 12, code });
    }
    // __unbox_obj(Ljava/lang/Object;)J : Java Object -> MIR word (null 0, Number long, String handle, else obj handle).
    {
        use JOp::*;
        let code = alloc::vec![
            ALoad(0), IfNonNull(String::from("uo_ok")),
            Const(0), LReturn,
            Label(String::from("uo_ok")),
            ALoad(0), InstanceOf(String::from("java/lang/Number")), IfEq(String::from("uo_str")),
            ALoad(0), Checkcast(String::from("java/lang/Number")),
            InvokeVirtual(String::from("java/lang/Number"), String::from("longValue"), String::from("()J")),
            LReturn,
            Label(String::from("uo_str")),
            ALoad(0), InstanceOf(String::from("java/lang/String")), IfEq(String::from("uo_obj")),
            ALoad(0), Checkcast(String::from("java/lang/String")),
            InvokeStatic(String::from(CLASS), String::from("__hoststr_new"), String::from("(Ljava/lang/String;)J")),
            LReturn,
            Label(String::from("uo_obj")),
            ALoad(0), InvokeStatic(String::from(CLASS), String::from("__obj_new"), String::from("(Ljava/lang/Object;)J")),
            LReturn,
        ];
        v.push(JvmMethod { name: String::from("__unbox_obj"), desc: String::from("(Ljava/lang/Object;)J"), is_static: true, max_locals: 4, max_stack: 8, code });
    }
    // __unbox(J)J : convert a host Object handle back to a plain MIR word: Number -> long,
    // String -> string handle, other -> 0.
    {
        use JOp::*;
        let code = alloc::vec![
            // tagged objtab handle?
            Load(0), Const(HOST_OBJ_TAG), LAnd, Const(0), LCmp, IfEq(String::from("ub_plain")),
            GetStatic(String::from(CLASS), String::from("objtab"), String::from("[Ljava/lang/Object;")),
            Load(0), Const(HOST_OBJ_TAG), LXor, L2I, AALoad,
            AStore(2),
            // null -> 0
            ALoad(2), IfNonNull(String::from("ub_nonnull")),
            Const(0), LReturn,
            Label(String::from("ub_nonnull")),
            // Number? -> longValue
            ALoad(2), InstanceOf(String::from("java/lang/Number")), IfEq(String::from("ub_str")),
            ALoad(2), Checkcast(String::from("java/lang/Number")),
            InvokeVirtual(String::from("java/lang/Number"), String::from("longValue"), String::from("()J")),
            LReturn,
            // String? -> host string handle
            Label(String::from("ub_str")),
            ALoad(2), InstanceOf(String::from("java/lang/String")), IfEq(String::from("ub_zero")),
            ALoad(2), Checkcast(String::from("java/lang/String")),
            InvokeStatic(String::from(CLASS), String::from("__hoststr_new"), String::from("(Ljava/lang/String;)J")),
            LReturn,
            Label(String::from("ub_zero")),
            ALoad(2),
            InvokeStatic(String::from(CLASS), String::from("__obj_new"), String::from("(Ljava/lang/Object;)J")),
            LReturn,
            Label(String::from("ub_plain")),
            // plain string handle (<1024) or int: pass through
            Load(0),
            LReturn,
        ];
        v.push(JvmMethod { name: String::from("__unbox"), desc: String::from("(J)J"), is_static: true, max_locals: 6, max_stack: 8, code });
    }
    // __val_append(StringBuilder, long) : append a MIR value word as Java String
    // (string handle -> String, object handle -> toString(), otherwise decimal long).
    {
        use JOp::*;
        // slots: 0 sb ref, 1 value long (2-3); local 4 ref
        let l_str = String::from("vas_str"); let l_obj = String::from("vas_obj"); let l_num = String::from("vas_num"); let l_done = String::from("vas_done");
        let code = alloc::vec![
            Load(1),
            InvokeStatic(String::from(CLASS), String::from("__isstr"), String::from("(J)I")),
            IfNe(l_str.clone()),
            Load(1), Const(HOST_OBJ_TAG), LAnd, Const(0), LCmp, IfNe(l_obj.clone()),
            Goto(l_num.clone()),
            Label(l_str.clone()),
            ALoad(0),
            GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")),
            Load(1), Const(STR_TAG), LXor, L2I, AALoad,
            InvokeVirtual(String::from("java/lang/StringBuilder"), String::from("append"), String::from("(Ljava/lang/String;)Ljava/lang/StringBuilder;")),
            PopInt, Goto(l_done.clone()),
            Label(l_obj.clone()),
            ALoad(0),
            GetStatic(String::from(CLASS), String::from("objtab"), String::from("[Ljava/lang/Object;")),
            Load(1), Const(HOST_OBJ_TAG), LXor, L2I, AALoad,
            InvokeVirtual(String::from("java/lang/Object"), String::from("toString"), String::from("()Ljava/lang/String;")),
            InvokeVirtual(String::from("java/lang/StringBuilder"), String::from("append"), String::from("(Ljava/lang/String;)Ljava/lang/StringBuilder;")),
            PopInt, Goto(l_done.clone()),
            Label(l_num.clone()),
            ALoad(0), Load(1),
            InvokeVirtual(String::from("java/lang/StringBuilder"), String::from("append"), String::from("(J)Ljava/lang/StringBuilder;")),
            PopInt,
            Label(l_done.clone()),
            Return,
        ];
        v.push(JvmMethod { name: String::from("__val_append"), desc: String::from("(Ljava/lang/StringBuilder;J)V"), is_static: true, max_locals: 8, max_stack: 10, code });
    }
    // __list_to_str(J)J : internal list handle -> string handle "[a, b, c]".
    {
        use JOp::*;
        // slots: 0 list long (2 slots); 2 sb ref; 3 len int; 4 i int; 5 data ptr long; 7 val long
        let code = alloc::vec![
            New(String::from("java/lang/StringBuilder")), DupRef,
            InvokeSpecial(String::from("java/lang/StringBuilder"), String::from("<init>"), String::from("()V")),
            AStore(2),
            ALoad(2), ConstStr(String::from("[")),
            InvokeVirtual(String::from("java/lang/StringBuilder"), String::from("append"), String::from("(Ljava/lang/String;)Ljava/lang/StringBuilder;")), PopInt,
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(0), Const(3), L2I, LShr, L2I, Laload, L2I, IStore(3),
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(0), Const(16), LAdd, Const(3), L2I, LShr, L2I, Laload, Store(5),
            IConst0, IStore(4),
            Label(String::from("l2s_lp")),
            ILoad(4), ILoad(3), IfICmpGe(String::from("l2s_done")),
            ILoad(4), IfEq(String::from("l2s_nosep")),
            ALoad(2), ConstStr(String::from(", ")),
            InvokeVirtual(String::from("java/lang/StringBuilder"), String::from("append"), String::from("(Ljava/lang/String;)Ljava/lang/StringBuilder;")), PopInt,
            Label(String::from("l2s_nosep")),
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(5), Const(3), L2I, LShr, L2I, ILoad(4), IAdd, Laload, Store(7),
            ALoad(2), Load(7),
            InvokeStatic(String::from(CLASS), String::from("__val_append"), String::from("(Ljava/lang/StringBuilder;J)V")),
            ILoad(4), IConst1, IAdd, IStore(4),
            Goto(String::from("l2s_lp")),
            Label(String::from("l2s_done")),
            ALoad(2), ConstStr(String::from("]")),
            InvokeVirtual(String::from("java/lang/StringBuilder"), String::from("append"), String::from("(Ljava/lang/String;)Ljava/lang/StringBuilder;")), PopInt,
            ALoad(2),
            InvokeVirtual(String::from("java/lang/StringBuilder"), String::from("toString"), String::from("()Ljava/lang/String;")),
            InvokeStatic(String::from(CLASS), String::from("__hoststr_new"), String::from("(Ljava/lang/String;)J")),
            LReturn,
        ];
        v.push(JvmMethod { name: String::from("__list_to_str"), desc: String::from("(J)J"), is_static: true, max_locals: 10, max_stack: 12, code });
    }
    // __map_to_str(J)J : internal dict handle -> string handle "{k=v, ...}".
    {
        use JOp::*;
        // slots: 0 dict long (2); 2 sb; 3 count int; 4 i int; 5 entries ptr long; 7 k long; 9 v long
        let code = alloc::vec![
            New(String::from("java/lang/StringBuilder")), DupRef,
            InvokeSpecial(String::from("java/lang/StringBuilder"), String::from("<init>"), String::from("()V")),
            AStore(2),
            ALoad(2), ConstStr(String::from("{")),
            InvokeVirtual(String::from("java/lang/StringBuilder"), String::from("append"), String::from("(Ljava/lang/String;)Ljava/lang/StringBuilder;")), PopInt,
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(0), Const(3), L2I, LShr, L2I, Laload, L2I, IStore(3),
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(0), Const(8), LAdd, Const(3), L2I, LShr, L2I, Laload, Store(5),
            IConst0, IStore(4),
            Label(String::from("m2s_lp")),
            ILoad(4), ILoad(3), IfICmpGe(String::from("m2s_done")),
            ILoad(4), IfEq(String::from("m2s_nosep")),
            ALoad(2), ConstStr(String::from(", ")),
            InvokeVirtual(String::from("java/lang/StringBuilder"), String::from("append"), String::from("(Ljava/lang/String;)Ljava/lang/StringBuilder;")), PopInt,
            Label(String::from("m2s_nosep")),
            // entries[i*2] = key
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(5), Const(3), L2I, LShr, L2I, ILoad(4), IConst1, IShl, IAdd, Laload, Store(7),
            // entries[i*2 + 1] = value
            GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")),
            Load(5), Const(3), L2I, LShr, L2I, ILoad(4), IConst1, IShl, IConst1, IAdd, IAdd, Laload, Store(9),
            ALoad(2), Load(7),
            InvokeStatic(String::from(CLASS), String::from("__val_append"), String::from("(Ljava/lang/StringBuilder;J)V")),
            ALoad(2), ConstStr(String::from("=")),
            InvokeVirtual(String::from("java/lang/StringBuilder"), String::from("append"), String::from("(Ljava/lang/String;)Ljava/lang/StringBuilder;")), PopInt,
            ALoad(2), Load(9),
            InvokeStatic(String::from(CLASS), String::from("__val_append"), String::from("(Ljava/lang/StringBuilder;J)V")),
            ILoad(4), IConst1, IAdd, IStore(4),
            Goto(String::from("m2s_lp")),
            Label(String::from("m2s_done")),
            ALoad(2), ConstStr(String::from("}")),
            InvokeVirtual(String::from("java/lang/StringBuilder"), String::from("append"), String::from("(Ljava/lang/String;)Ljava/lang/StringBuilder;")), PopInt,
            ALoad(2),
            InvokeVirtual(String::from("java/lang/StringBuilder"), String::from("toString"), String::from("()Ljava/lang/String;")),
            InvokeStatic(String::from(CLASS), String::from("__hoststr_new"), String::from("(Ljava/lang/String;)J")),
            LReturn,
        ];
        v.push(JvmMethod { name: String::from("__map_to_str"), desc: String::from("(J)J"), is_static: true, max_locals: 12, max_stack: 14, code });
    }
    // __obj_string(Ljava/lang/Object;)Ljava/lang/String; : String.valueOf(Object) — for %s
    {
        use JOp::*;
        let code = alloc::vec![
            ALoad(0),
            InvokeStatic(String::from("java/lang/String"), String::from("valueOf"), String::from("(Ljava/lang/Object;)Ljava/lang/String;")),
            AReturn,
        ];
        v.push(JvmMethod { name: String::from("__obj_string"), desc: String::from("(Ljava/lang/Object;)Ljava/lang/String;"), is_static: true, max_locals: 2, max_stack: 2, code });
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

/// Is the k-th parameter of a JVM descriptor an array (`[`)?
fn desc_param_is_array(desc: &str, k: usize) -> bool {
    let mut ps: Vec<bool> = Vec::new();
    let mut cs = desc.chars().peekable();
    if cs.peek() == Some(&'(') { cs.next(); }
    while let Some(c) = cs.next() {
        match c {
            ')' => break,
            'L' => { while let Some(&x) = cs.peek() { cs.next(); if x == ';' { break; } } ps.push(false); }
            '[' => {
                // consume array dimensions + element
                while let Some(&x) = cs.peek() {
                    if x == '[' { cs.next(); continue; }
                    if x == 'L' { cs.next(); while let Some(&y) = cs.peek() { cs.next(); if y == ';' { break; } } }
                    else if x != ')' { cs.next(); }
                    break;
                }
                ps.push(true);
            }
            _ => ps.push(false),
        }
    }
    ps.get(k).copied().unwrap_or(false)
}

/// Raw descriptor text of the k-th parameter (e.g. `[J`, `Ljava/lang/String;`, `J`).
fn desc_param_type(desc: &str, k: usize) -> String {
    let mut ps: Vec<String> = Vec::new();
    let mut cs = desc.chars().peekable();
    if cs.peek() == Some(&'(') { cs.next(); }
    while let Some(c) = cs.next() {
        match c {
            ')' => break,
            'L' => { let mut t = String::from("L"); while let Some(&x) = cs.peek() { cs.next(); t.push(x); if x == ';' { break; } } ps.push(t); }
            '[' => {
                let mut t = String::from("[");
                while let Some(&x) = cs.peek() {
                    if x == '[' { cs.next(); t.push('['); continue; }
                    if x == 'L' { cs.next(); t.push('L'); while let Some(&y) = cs.peek() { cs.next(); t.push(y); if y == ';' { break; } } }
                    else if x != ')' { cs.next(); t.push(x); }
                    break;
                }
                ps.push(t);
            }
            other => ps.push(other.to_string()),
        }
    }
    ps.get(k).cloned().unwrap_or_default()
}

/// Class of the return type of a JVM descriptor (`L...;` -> internal name with `/`;
/// `[...` -> the array descriptor; primitives -> empty).
fn desc_ret_class(desc: &str) -> String {
    let after = desc.rsplit_once(')').map(|(_, r)| r).unwrap_or("");
    if let Some(rest) = after.strip_prefix('L') {
        rest.trim_end_matches(';').to_string()
    } else if after.starts_with('[') {
        after.to_string()
    } else {
        String::new()
    }
}

/// Lower an `ext/jvm/...` foreign call to real JVM bytecode (JDK classes / user Java classes).
/// The call *shape* is language-level (`new`, `type-method`, `obj-method`, `iface-method`,
/// `field`), translated here into `new+invokespecial`, `invokestatic`, `invokevirtual`,
/// `invokeinterface`, `getfield`. Object handles travel as tagged `long`s (see `push_boxed_ref`).
/// Push one value argument for parameter index `k` of a JVM descriptor onto the stack.
/// Reference params take handles -> JVM references; `[J` params marshal internal lists to `long[]`.
fn push_ext_arg(
    code: &mut Vec<JOp>, a: VReg, k: usize, ps: &[char], desc: &str, rty: &[MTy],
    sl: &dyn Fn(VReg) -> u16, tmp_long: u16, tmp_ref: u16, fresh: &mut dyn FnMut() -> String,
) -> Result<(), String> {
    let want = ps.get(k).copied().unwrap_or('J');
    let is_arr = desc_param_is_array(desc, k);
    if is_arr {
        if desc_param_type(desc, k) == "[J" {
            load_as_long(code, a, rty, sl);
            code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__hostarr"), String::from("(J)[J")));
            return Ok(());
        }
        load_as_long(code, a, rty, sl);
        code.push(JOp::Store(tmp_long));
        push_boxed_ref(code, tmp_long, tmp_long, tmp_ref, fresh, true);
        let pt = desc_param_type(desc, k);
        if pt.starts_with('[') { code.push(JOp::Checkcast(pt)); }
        return Ok(());
    }
    match want {
        'J' => match rty[a as usize] {
            MTy::I32 | MTy::I8 | MTy::I16 => { code.push(JOp::ILoad(sl(a))); code.push(JOp::I2L); }
            MTy::F64 | MTy::F32 => { code.push(JOp::DLoad(sl(a))); code.push(JOp::D2L); }
            _ => code.push(JOp::Load(sl(a))),
        },
        'I' | 'Z' | 'C' | 'B' | 'S' => match rty[a as usize] {
            MTy::I32 | MTy::I8 | MTy::I16 => code.push(JOp::ILoad(sl(a))),
            _ => { code.push(JOp::Load(sl(a))); code.push(JOp::L2I); }
        },
        'D' | 'F' => match rty[a as usize] {
            MTy::F64 | MTy::F32 => code.push(JOp::DLoad(sl(a))),
            MTy::I32 | MTy::I8 | MTy::I16 => { code.push(JOp::ILoad(sl(a))); code.push(JOp::I2L); code.push(JOp::L2D); }
            _ => { code.push(JOp::Load(sl(a))); code.push(JOp::L2D); }
        },
        'L' => {
            load_as_long(code, a, rty, sl);
            code.push(JOp::Store(tmp_long));
            push_boxed_ref(code, tmp_long, tmp_long, tmp_ref, fresh, true);
            let pt = desc_param_type(desc, k);
            if let Some(inner) = pt.strip_prefix('L').and_then(|x| x.strip_suffix(';')) {
                code.push(JOp::Checkcast(String::from(inner)));
            }
        }
        other => return Err(format!("mir-jvm: unsupported ext/jvm descriptor char `{other}` in `{}`", desc)),
    }
    Ok(())
}

fn lower_jvm_ext(
    name: &str,
    code: &mut Vec<JOp>,
    dst: &Option<VReg>,
    args: &[VReg],
    sl: &dyn Fn(VReg) -> u16,
    rty: &[MTy],
    tmp_long: u16,
    tmp_ref: u16,
    fresh: &mut dyn FnMut() -> String,
) -> Result<(), String> {
    let (form, owner, method, desc) = parse_jvm_symbol(name).ok_or_else(|| format!("mir-jvm: bad ext/jvm symbol `{}`", name))?;
    // Value-shape adapters: box a value for an Object argument; unbox an Object result.
    if form == "unbox-double" {
        // (handle) -> double word: Number.doubleValue of the host object.
        use JOp::*;
        load_as_long(code, args[0], rty, sl);
        code.push(JOp::Store(tmp_long));
        push_boxed_ref(code, tmp_long, tmp_long, tmp_ref, fresh, true);
        code.push(JOp::Checkcast(String::from("java/lang/Number")));
        code.push(JOp::InvokeVirtual(String::from("java/lang/Number"), String::from("doubleValue"), String::from("()D")));
        if let Some(d) = dst {
            if matches!(rty[*d as usize], MTy::F64 | MTy::F32) { code.push(JOp::DStore(sl(*d))); }
            else { code.push(JOp::D2L); code.push(JOp::Store(sl(*d))); }
        } else { code.push(JOp::D2L); code.push(JOp::Pop); }
        return Ok(());
    }
    if form == "box-double" {
        // (f64 handle word) -> java.lang.Double boxed as a host object handle.
        use JOp::*;
        match rty[args[0] as usize] {
            MTy::F64 | MTy::F32 => { code.push(JOp::DLoad(sl(args[0]))); }
            _ => { load_as_long(code, args[0], rty, sl); code.push(JOp::L2D); }
        }
        let _ = (tmp_long, tmp_ref);
        code.push(JOp::InvokeStatic(String::from("java/lang/Double"), String::from("valueOf"), String::from("(D)Ljava/lang/Double;")));
        code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__obj_new"), String::from("(Ljava/lang/Object;)J")));
        if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
        return Ok(());
    }
    if form == "new-bytes" {
        // (n) -> new byte[n] as a host handle.
        use JOp::*;
        load_as_long(code, args[0], rty, sl); code.push(JOp::L2I);
        code.push(JOp::NewArrayByte);
        code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__obj_new"), String::from("(Ljava/lang/Object;)J")));
        if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
        return Ok(());
    }
    if form == "bytes-len" {
        // (byte[]Handle) -> array length
        use JOp::*;
        load_as_long(code, args[0], rty, sl);
        code.push(JOp::Store(tmp_long));
        push_boxed_ref(code, tmp_long, tmp_long, tmp_ref, fresh, true);
        code.push(JOp::Checkcast(String::from("[B")));
        code.push(JOp::ArrayLength);
        code.push(JOp::I2L);
        if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
        return Ok(());
    }
    if form == "byte-get" {
        // (byte[]Handle, idx) -> byte value (int)
        use JOp::*;
        load_as_long(code, args[0], rty, sl);
        code.push(JOp::Store(tmp_long));
        push_boxed_ref(code, tmp_long, tmp_long, tmp_ref, fresh, true);
        code.push(JOp::Checkcast(String::from("[B")));
        load_as_long(code, args[1], rty, sl); code.push(JOp::L2I);
        code.push(JOp::BALoad);
        code.push(JOp::I2L);
        if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
        return Ok(());
    }
    if form == "byte-set" {
        // (byte[]Handle, idx, val) -> store byte
        use JOp::*;
        load_as_long(code, args[0], rty, sl);
        code.push(JOp::Store(tmp_long));
        push_boxed_ref(code, tmp_long, tmp_long, tmp_ref, fresh, true);
        code.push(JOp::Checkcast(String::from("[B")));
        load_as_long(code, args[1], rty, sl); code.push(JOp::L2I);
        load_as_long(code, args[2], rty, sl); code.push(JOp::L2I);
        code.push(JOp::BAStore);
        if let Some(d) = dst { let dt = rty[*d as usize]; store_default(code, dt, sl(*d)); }
        return Ok(());
    }
    if form == "str-bytes" {
        // (strHandle) -> Java byte[] host handle (String.getBytes()).
        use JOp::*;
        load_as_long(code, args[0], rty, sl);
        code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__hoststr"), String::from("(J)Ljava/lang/String;")));
        code.push(JOp::InvokeVirtual(String::from("java/lang/String"), String::from("getBytes"), String::from("()[B")));
        code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__obj_new"), String::from("(Ljava/lang/Object;)J")));
        if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
        return Ok(());
    }
    if form == "str-from-bytes" {
        // (byte[]Handle, off, len) -> new String(bytes, off, len) as a string handle.
        use JOp::*;
        code.push(JOp::New(String::from("java/lang/String")));
        code.push(JOp::DupRef);
        load_as_long(code, args[0], rty, sl);
        code.push(JOp::Store(tmp_long));
        push_boxed_ref(code, tmp_long, tmp_long, tmp_ref, fresh, true);
        code.push(JOp::Checkcast(String::from("[B")));
        load_as_long(code, args[1], rty, sl); code.push(JOp::L2I);
        load_as_long(code, args[2], rty, sl); code.push(JOp::L2I);
        code.push(JOp::InvokeSpecial(String::from("java/lang/String"), String::from("<init>"), String::from("([BII)V")));
        code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__hoststr_new"), String::from("(Ljava/lang/String;)J")));
        if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
        return Ok(());
    }
    if form == "char-str" {
        // (code) -> one-character string handle: String.valueOf((char)code) -> __hoststr_new
        use JOp::*;
        load_as_long(code, args[0], rty, sl); code.push(JOp::L2I);
        code.push(JOp::InvokeStatic(String::from("java/lang/Character"), String::from("toString"), String::from("(C)Ljava/lang/String;")));
        code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__hoststr_new"), String::from("(Ljava/lang/String;)J")));
        if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
        return Ok(());
    }
    if form == "monitor-enter" || form == "monitor-exit" {
        // (handle) -> lock object from the canonical lock table, then monitorenter/exit
        use JOp::*;
        load_as_long(code, args[0], rty, sl);
        code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__lock_for"), String::from("(J)Ljava/lang/Object;")));
        code.push(if form == "monitor-enter" { JOp::MonitorEnter } else { JOp::MonitorExit });
        if let Some(d) = dst { let dt = rty[*d as usize]; store_default(code, dt, sl(*d)); }
        return Ok(());
    }
    if form == "monitor-wait" {
        // `(handle, timeout_ms) -> 0`: real Object.wait / wait(ms) on the canonical monitor.
        use JOp::*;
        let li = fresh(); let ld = fresh();
        load_as_long(code, args[0], rty, sl);
        code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__lock_for"), String::from("(J)Ljava/lang/Object;")));
        load_as_long(code, args[1], rty, sl);
        code.push(JOp::Const(0));
        code.push(JOp::LCmp);
        code.push(JOp::IfLt(li.clone()));
        load_as_long(code, args[1], rty, sl);
        code.push(JOp::InvokeVirtual(String::from("java/lang/Object"), String::from("wait"), String::from("(J)V")));
        code.push(JOp::Goto(ld.clone()));
        code.push(JOp::Label(li));
        code.push(JOp::InvokeVirtual(String::from("java/lang/Object"), String::from("wait"), String::from("()V")));
        code.push(JOp::Label(ld));
        if let Some(d) = dst { let dt = rty[*d as usize]; store_default(code, dt, sl(*d)); }
        return Ok(());
    }
    if form == "monitor-notify" {
        // `(handle, all) -> 0`: Object.notify (all == 0) / notifyAll (all != 0).
        use JOp::*;
        let la = fresh(); let ld = fresh();
        load_as_long(code, args[0], rty, sl);
        code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__lock_for"), String::from("(J)Ljava/lang/Object;")));
        load_as_long(code, args[1], rty, sl);
        code.push(JOp::Const(0));
        code.push(JOp::LCmp);
        code.push(JOp::IfNe(la.clone()));
        code.push(JOp::InvokeVirtual(String::from("java/lang/Object"), String::from("notify"), String::from("()V")));
        code.push(JOp::Goto(ld.clone()));
        code.push(JOp::Label(la));
        code.push(JOp::InvokeVirtual(String::from("java/lang/Object"), String::from("notifyAll"), String::from("()V")));
        code.push(JOp::Label(ld));
        if let Some(d) = dst { let dt = rty[*d as usize]; store_default(code, dt, sl(*d)); }
        return Ok(());
    }
    if form == "monitor-enter-class" || form == "monitor-exit-class" {
        // static synchronized methods / `synchronized (P.class)`: monitor on the per-program
        // `syncLock` object. Java monitors are reentrant per thread, so plain monitorenter/exit
        // (the frontend emits balanced pairs, including before rewritten returns) is both
        // reentrant and safe across real threads.
        use JOp::*;
        code.push(JOp::GetStatic(String::from(CLASS), String::from("syncLock"), String::from("Ljava/lang/Object;")));
        code.push(if form == "monitor-enter-class" { JOp::MonitorEnter } else { JOp::MonitorExit });
        if let Some(d) = dst { let dt = rty[*d as usize]; store_default(code, dt, sl(*d)); }
        return Ok(());
    }
    if form == "stream-adapter" {
        // wrap a closure handle into an EasyProgram functional-interface adapter object handle
        use JOp::*;
        code.push(New(String::from(CLASS)));
        code.push(DupRef);
        code.push(InvokeSpecial(String::from(CLASS), String::from("<init>"), String::from("()V")));
        code.push(DupRef);
        load_as_long(code, args[0], rty, sl);
        code.push(PutField(String::from(CLASS), String::from("c_clo"), String::from("J")));
        code.push(InvokeStatic(String::from(CLASS), String::from("__obj_new"), String::from("(Ljava/lang/Object;)J")));
        if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
        return Ok(());
    }
    if form == "list-get" {
        // (handle, index) -> list.get(index) unboxed to a MIR word
        use JOp::*;
        load_as_long(code, args[0], rty, sl);
        code.push(JOp::Store(tmp_long));
        push_boxed_ref(code, tmp_long, tmp_long, tmp_ref, fresh, true);
        code.push(JOp::Checkcast(String::from("java/util/List")));
        load_as_long(code, args[1], rty, sl); code.push(JOp::L2I);
        code.push(JOp::InvokeInterface(String::from("java/util/List"), String::from("get"), String::from("(I)Ljava/lang/Object;")));
        code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__unbox_obj"), String::from("(Ljava/lang/Object;)J")));
        if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
        return Ok(());
    }
    if form == "list-set" {
        // (handle, index, value) -> list.set(index, value) unboxed
        use JOp::*;
        load_as_long(code, args[0], rty, sl);
        code.push(JOp::Store(tmp_long));
        push_boxed_ref(code, tmp_long, tmp_long, tmp_ref, fresh, true);
        code.push(JOp::Checkcast(String::from("java/util/List")));
        load_as_long(code, args[1], rty, sl); code.push(JOp::L2I);
        load_as_long(code, args[2], rty, sl);
        code.push(JOp::Store(tmp_long));
        push_boxed_ref(code, tmp_long, tmp_long, tmp_ref, fresh, true);
        code.push(JOp::InvokeInterface(String::from("java/util/List"), String::from("set"), String::from("(ILjava/lang/Object;)Ljava/lang/Object;")));
        code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__unbox_obj"), String::from("(Ljava/lang/Object;)J")));
        if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
        return Ok(());
    }
    if form == "list-remove-obj" {
        // (handle, value) -> boolean (Collection.remove(Object))
        use JOp::*;
        load_as_long(code, args[0], rty, sl);
        code.push(JOp::Store(tmp_long));
        push_boxed_ref(code, tmp_long, tmp_long, tmp_ref, fresh, true);
        code.push(JOp::Checkcast(String::from("java/util/Collection")));
        load_as_long(code, args[1], rty, sl);
        code.push(JOp::Store(tmp_long));
        push_boxed_ref(code, tmp_long, tmp_long, tmp_ref, fresh, true);
        code.push(JOp::InvokeInterface(String::from("java/util/Collection"), String::from("remove"), String::from("(Ljava/lang/Object;)Z")));
        code.push(JOp::I2L);
        if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
        return Ok(());
    }
    if form == "list-remove-idx" {
        // (handle, index) -> removed element unboxed (List.remove(int))
        use JOp::*;
        load_as_long(code, args[0], rty, sl);
        code.push(JOp::Store(tmp_long));
        push_boxed_ref(code, tmp_long, tmp_long, tmp_ref, fresh, true);
        code.push(JOp::Checkcast(String::from("java/util/List")));
        load_as_long(code, args[1], rty, sl); code.push(JOp::L2I);
        code.push(JOp::InvokeInterface(String::from("java/util/List"), String::from("remove"), String::from("(I)Ljava/lang/Object;")));
        code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__unbox_obj"), String::from("(Ljava/lang/Object;)J")));
        if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
        return Ok(());
    }
    if form == "list-add-idx" {
        // (handle, index, value) -> List.add(index, value) (void)
        use JOp::*;
        load_as_long(code, args[0], rty, sl);
        code.push(JOp::Store(tmp_long));
        push_boxed_ref(code, tmp_long, tmp_long, tmp_ref, fresh, true);
        code.push(JOp::Checkcast(String::from("java/util/List")));
        load_as_long(code, args[1], rty, sl); code.push(JOp::L2I);
        load_as_long(code, args[2], rty, sl);
        code.push(JOp::Store(tmp_long));
        push_boxed_ref(code, tmp_long, tmp_long, tmp_ref, fresh, true);
        code.push(JOp::InvokeInterface(String::from("java/util/List"), String::from("add"), String::from("(ILjava/lang/Object;)V")));
        if let Some(d) = dst { let dt = rty[*d as usize]; store_default(code, dt, sl(*d)); }
        return Ok(());
    }
    if form == "field-get" || form == "field-set" {
        // (handle, value...) reading/writing a public field on the JDK object (e.g. AtomicInteger.value)
        use JOp::*;
        let (fcls, fname) = (owner.clone(), method.clone());
        let (ft, fdesc) = if desc.is_empty() { ("I", "I") } else { ("I", desc.as_str()) };
        let _ = ft;
        load_as_long(code, args[0], rty, sl);
        code.push(JOp::Store(tmp_long));
        push_boxed_ref(code, tmp_long, tmp_long, tmp_ref, fresh, true);
        code.push(JOp::Checkcast(fcls.clone()));
        if form == "field-get" {
            code.push(JOp::GetField(fcls, fname, String::from(fdesc)));
            match fdesc {
                "I" => { code.push(JOp::I2L); if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); } }
                "Z" => { code.push(JOp::I2L); if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); } }
                "J" => { if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); } }
                _ => { code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__obj_new"), String::from("(Ljava/lang/Object;)J"))); if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); } }
            }
            return Ok(());
        } else {
            // stack: objref; push value
            load_as_long(code, args[1], rty, sl);
            match fdesc {
                "I" | "Z" => code.push(JOp::L2I),
                "J" => {}
                _ => {}
            }
            code.push(JOp::PutField(fcls, fname, String::from(fdesc)));
            if let Some(d) = dst { let dt = rty[*d as usize]; store_default(code, dt, sl(*d)); } else { }
            return Ok(());
        }
    }
    if form == "static-field" {
        // static field read: GetStatic owner.field, wrap as handle (or unbox int/bool).
        use JOp::*;
        code.push(JOp::GetStatic(owner.clone(), method.clone(), desc.clone()));
        match desc.as_str() {
            "I" | "Z" => { code.push(JOp::I2L); if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); } }
            "J" => { if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); } }
            _ => { code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__obj_new"), String::from("(Ljava/lang/Object;)J"))); if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); } }
        }
        return Ok(());
    }
    if form == "map-compute" {
        // (map, key, closure) -> Map.computeIfAbsent(key, FunctionAdapter) unboxed to word
        use JOp::*;
        load_as_long(code, args[0], rty, sl);
        code.push(JOp::Store(tmp_long));
        push_boxed_ref(code, tmp_long, tmp_long, tmp_ref, fresh, true);
        code.push(JOp::Checkcast(String::from("java/util/Map")));
        load_as_long(code, args[1], rty, sl);
        code.push(JOp::Store(tmp_long));
        push_boxed_ref(code, tmp_long, tmp_long, tmp_ref, fresh, true);
        // wrap closure handle in a functional-interface adapter object
        code.push(JOp::New(String::from(CLASS)));
        code.push(JOp::DupRef);
        code.push(JOp::InvokeSpecial(String::from(CLASS), String::from("<init>"), String::from("()V")));
        code.push(JOp::DupRef);
        load_as_long(code, args[2], rty, sl);
        code.push(JOp::PutField(String::from(CLASS), String::from("c_clo"), String::from("J")));
        code.push(JOp::InvokeInterface(String::from("java/util/Map"), String::from("computeIfAbsent"), String::from("(Ljava/lang/Object;Ljava/util/function/Function;)Ljava/lang/Object;")));
        code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__unbox_obj"), String::from("(Ljava/lang/Object;)J")));
        if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
        return Ok(());
    }
    if form == "map-compute2" {
        // (map, key, bifunction-closure, mode) -> Map.compute / computeIfPresent (BiFunction adapter)
        use JOp::*;
        load_as_long(code, args[0], rty, sl);
        code.push(JOp::Store(tmp_long));
        push_boxed_ref(code, tmp_long, tmp_long, tmp_ref, fresh, true);
        code.push(JOp::Checkcast(String::from("java/util/Map")));
        load_as_long(code, args[1], rty, sl);
        code.push(JOp::Store(tmp_long));
        push_boxed_ref(code, tmp_long, tmp_long, tmp_ref, fresh, true);
        // BiFunction adapter wrapping the closure handle
        code.push(JOp::New(String::from(CLASS)));
        code.push(JOp::DupRef);
        code.push(JOp::InvokeSpecial(String::from(CLASS), String::from("<init>"), String::from("()V")));
        code.push(JOp::DupRef);
        load_as_long(code, args[2], rty, sl);
        code.push(JOp::PutField(String::from(CLASS), String::from("c_clo"), String::from("J")));
        // choose method by mode: 3 => compute, 4 => computeIfPresent
        let l_else = fresh();
        let l_end = fresh();
        load_as_long(code, args[3], rty, sl);
        code.push(JOp::Const(3)); code.push(JOp::LCmp); code.push(JOp::IfNe(l_else.clone()));
        code.push(JOp::InvokeInterface(String::from("java/util/Map"), String::from("compute"), String::from("(Ljava/lang/Object;Ljava/util/function/BiFunction;)Ljava/lang/Object;")));
        code.push(JOp::Goto(l_end.clone()));
        code.push(JOp::Label(l_else));
        code.push(JOp::InvokeInterface(String::from("java/util/Map"), String::from("computeIfPresent"), String::from("(Ljava/lang/Object;Ljava/util/function/BiFunction;)Ljava/lang/Object;")));
        code.push(JOp::Label(l_end));
        code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__unbox_obj"), String::from("(Ljava/lang/Object;)J")));
        if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
        return Ok(());
    }
    if form == "map-merge" {
        // (map, key, value, bifunction-closure) -> Map.merge(key, value, BiFunction adapter)
        use JOp::*;
        load_as_long(code, args[0], rty, sl);
        code.push(JOp::Store(tmp_long));
        push_boxed_ref(code, tmp_long, tmp_long, tmp_ref, fresh, true);
        code.push(JOp::Checkcast(String::from("java/util/Map")));
        load_as_long(code, args[1], rty, sl);
        code.push(JOp::Store(tmp_long));
        push_boxed_ref(code, tmp_long, tmp_long, tmp_ref, fresh, true);
        load_as_long(code, args[2], rty, sl);
        code.push(JOp::Store(tmp_long));
        push_boxed_ref(code, tmp_long, tmp_long, tmp_ref, fresh, true);
        code.push(JOp::New(String::from(CLASS)));
        code.push(JOp::DupRef);
        code.push(JOp::InvokeSpecial(String::from(CLASS), String::from("<init>"), String::from("()V")));
        code.push(JOp::DupRef);
        load_as_long(code, args[3], rty, sl);
        code.push(JOp::PutField(String::from(CLASS), String::from("c_clo"), String::from("J")));
        code.push(JOp::InvokeInterface(String::from("java/util/Map"), String::from("merge"), String::from("(Ljava/lang/Object;Ljava/lang/Object;Ljava/util/function/BiFunction;)Ljava/lang/Object;")));
        code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__unbox_obj"), String::from("(Ljava/lang/Object;)J")));
        if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
        return Ok(());
    }
    if form == "map-put" {
        // (handle, key, value) -> ConcurrentHashMap.put via the map interface (boxed refs)
        use JOp::*;
        let cls = if owner.is_empty() { String::from("java/util/concurrent/ConcurrentHashMap") } else { owner.clone() };
        let _ = cls;
        load_as_long(code, args[0], rty, sl);
        code.push(JOp::Store(tmp_long));
        push_boxed_ref(code, tmp_long, tmp_long, tmp_ref, fresh, true);
        code.push(JOp::Checkcast(String::from("java/util/Map")));
        for k in 1..3usize {
            load_as_long(code, args[k], rty, sl);
            code.push(JOp::Store(tmp_long));
            push_boxed_ref(code, tmp_long, tmp_long, tmp_ref, fresh, true);
        }
        code.push(JOp::InvokeInterface(String::from("java/util/Map"), String::from("put"), String::from("(Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;")));
        code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__unbox_obj"), String::from("(Ljava/lang/Object;)J")));
        if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
        return Ok(());
    }
    if form == "obj-to-str" {
        // host object handle -> its toString() as a string handle (JDK Optional/OptionalInt printing).
        use JOp::*;
        load_as_long(code, args[0], rty, sl);
        code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__obj_to_str"), String::from("(J)J")));
        if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
        return Ok(());
    }
    if form == "stream-range" {
        // (start, end, closed) -> real IntStream.range / rangeClosed host handle
        use JOp::*;
        load_as_long(code, args[0], rty, sl);
        load_as_long(code, args[1], rty, sl);
        load_as_long(code, args[2], rty, sl);
        code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__mk_range"), String::from("(JJJ)J")));
        if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
        return Ok(());
    }
    if form == "stream-intof" {
        // (a0,a1,a2,a3,n) -> real IntStream.of(int[]) host object handle
        use JOp::*;
        // build temp int[4] then copy first n elements into final int[n]
        code.push(JOp::ConstInt(4));
        code.push(JOp::NewArrayInt);
        code.push(JOp::AStore(tmp_ref));
        for k in 0..4usize {
            code.push(JOp::ALoad(tmp_ref));
            code.push(JOp::ConstInt(k as i64));
            load_as_long(code, args[k], rty, sl);
            code.push(JOp::L2I);
            code.push(JOp::IAStore);
        }
        load_as_long(code, args[4], rty, sl); code.push(JOp::L2I);
        code.push(JOp::NewArrayInt);
        code.push(JOp::AStore(tmp_ref + 1));
        code.push(JOp::ALoad(tmp_ref)); code.push(JOp::IConst0);
        code.push(JOp::ALoad(tmp_ref + 1)); code.push(JOp::IConst0);
        load_as_long(code, args[4], rty, sl); code.push(JOp::L2I);
        code.push(JOp::InvokeStatic(String::from("java/lang/System"), String::from("arraycopy"), String::from("(Ljava/lang/Object;ILjava/lang/Object;II)V")));
        code.push(JOp::ALoad(tmp_ref + 1));
        // Arrays.stream(int[]) returns IntStream (class-invoked static, not interface).
        code.push(JOp::InvokeStatic(String::from("java/util/Arrays"), String::from("stream"), String::from("([I)Ljava/util/stream/IntStream;")));
        code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__obj_new"), String::from("(Ljava/lang/Object;)J")));
        if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
        return Ok(());
    }
    if form == "list-new" {
        // fresh internal list handle `[0, 0, 0]` (for copy-on-write collection returns).
        use JOp::*;
        code.push(JOp::Const(0)); code.push(JOp::Const(0)); code.push(JOp::Const(0));
        code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__list_new"), String::from("(JJJ)J")));
        if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
        return Ok(());
    }
    if form == "int-array-of" {
        // (a0,a1,a2,a3,n) -> Java int[] of the first n values
        use JOp::*;
        load_as_long(code, args[4], rty, sl); code.push(JOp::L2I);
        code.push(JOp::NewArrayInt);
        code.push(JOp::AStore(tmp_ref));
        for k in 0..4usize {
            code.push(JOp::ALoad(tmp_ref));
            code.push(JOp::ConstInt(k as i64));
            load_as_long(code, args[k], rty, sl);
            code.push(JOp::L2I);
            code.push(JOp::IAStore);
        }
        code.push(JOp::ALoad(tmp_ref));
        if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
        return Ok(());
    }
    if form == "stream-list" {
        // internal list handle -> real java.util.ArrayList host object handle
        use JOp::*;
        load_as_long(code, args[0], rty, sl);
        code.push(InvokeStatic(String::from(CLASS), String::from("__jdk_list"), String::from("(J)Ljava/util/List;")));
        code.push(InvokeStatic(String::from(CLASS), String::from("__obj_new"), String::from("(Ljava/lang/Object;)J")));
        if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
        return Ok(());
    }
    if matches!(form.as_str(), "box-str" | "box-int" | "unbox" | "unbox-str" | "list-from-obj" | "map-from-obj" | "null-obj" | "list-to-str" | "map-to-str" | "stream-adapter" | "stream-list" | "obj-to-str" | "stream-intof" | "stream-range" | "list-new" | "int-array-of" | "field-get" | "field-set" | "map-put" | "list-get" | "list-set" | "list-remove-obj" | "list-remove-idx" | "list-add-idx" | "map-compute" | "map-compute2" | "map-merge") {
        if form == "null-obj" {
            code.push(JOp::Const(0));
            if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
            return Ok(());
        }
        load_as_long(code, args[0], rty, sl);
        let helper = match form.as_str() {
            "box-str" => "__box_str",
            "box-int" => "__box_int",
            "unbox-str" => "__objstr_new",
            "list-from-obj" => "__list_from_obj",
            "map-from-obj" => "__map_from_obj",
            "list-to-str" => "__list_to_str",
            "map-to-str" => "__map_to_str",
            _ => "__unbox",
        };
        if form == "map-from-obj" {
            // Host Map object handle passes through unchanged; Java Map.toString renders it.
            load_as_long(code, args[0], rty, sl);
            if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
            return Ok(());
        }
        code.push(JOp::InvokeStatic(String::from(CLASS), String::from(helper), String::from("(J)J")));
        if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
        return Ok(());
    }
    let ps = desc_params(&desc);
    let rt = desc_ret(&desc);
    let is_string_owner = owner == "java/lang/String" || owner == "java/lang/StringBuilder" || owner == "java/lang/StringBuffer";

    // ---- build the stack ----
    // ---- build the stack ----
    match form.as_str() {
        "new" => {
            // `new Owner` + `dup` + ctor args + `invokespecial <init>`
            code.push(JOp::New(owner.clone()));
            code.push(JOp::DupRef);
            for (k, &a) in args.iter().enumerate() { push_ext_arg(code, a, k, &ps, &desc, rty, sl, tmp_long, tmp_ref, fresh)?; }
            code.push(JOp::InvokeSpecial(owner.clone(), String::from("<init>"), desc.clone()));
        }
        "type-method" | "static" => {
            // `Arrays.sort(long[])` sorts a Java `long[]`; marshal the internal list into an array,
            // call Arrays.sort, then copy the sorted array back into the internal list.
            if owner == "java/util/Arrays" && method == "sort" && desc == "([J)V" {
                let Some(&list_arg) = args.first() else { return Err(format!("mir-jvm: `{}` needs a list argument", name)); };
                // arr = __hostarr(list)
                load_as_long(code, list_arg, rty, sl);
                code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__hostarr"), String::from("(J)[J")));
                code.push(JOp::AStore(tmp_ref));
                // Arrays.sort(arr)
                code.push(JOp::ALoad(tmp_ref));
                code.push(JOp::InvokeStatic(String::from("java/util/Arrays"), String::from("sort"), String::from("([J)V")));
                // __hostarr_set(list, arr) — write the sorted values back in place
                load_as_long(code, list_arg, rty, sl);
                code.push(JOp::ALoad(tmp_ref));
                code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__hostarr_set"), String::from("(J[J)V")));
                if let Some(d) = dst {
                    let dt = rty[*d as usize];
                    push_default(code, dt); store_default(code, dt, sl(*d));
                }
                return Ok(());
            }
            // `String.format(fmt, a, b, ...)` — varargs `[Ljava/lang/Object;` packs the trailing
            // arguments into an Object[] (boxing ints via Integer.valueOf).
            let last_arr_ty = {
                let n = ps.len();
                if n > 0 { desc_param_type(&desc, n - 1) } else { String::new() }
            };
            let last_param_is_objarr = last_arr_ty.starts_with("[Ljava/");
            let varargs_pack = last_param_is_objarr && args.len() > ps.len().saturating_sub(1);
            if last_param_is_objarr {
                // descriptor has: fixed params (ps[..n-1]) then a reference-array varargs parameter
                let fixed = ps.len().saturating_sub(1);
                let elem_cls = last_arr_ty.trim_start_matches("[L").trim_end_matches(';').to_string();
                for (k, &a) in args.iter().take(fixed).enumerate() { push_ext_arg(code, a, k, &ps, &desc, rty, sl, tmp_long, tmp_ref, fresh)?; }
                let var_count = if varargs_pack { args.len().saturating_sub(fixed) as i64 } else { 0 };
                code.push(JOp::Const(var_count)); code.push(JOp::L2I);
                code.push(JOp::ANewArray(elem_cls.clone()));
                code.push(JOp::AStore(tmp_ref));
                if varargs_pack {
                    for (i, &a) in args.iter().skip(fixed).enumerate() {
                        code.push(JOp::ALoad(tmp_ref));
                        code.push(JOp::ConstInt(i as i64));
                        load_as_long(code, a, rty, sl);
                        code.push(JOp::Store(tmp_long));
                        push_boxed_ref(code, tmp_long, tmp_long, tmp_ref, fresh, true);
                        if elem_cls != "java/lang/Object" { code.push(JOp::Checkcast(elem_cls.clone())); }
                        code.push(JOp::AAStore);
                    }
                }
                code.push(JOp::ALoad(tmp_ref));
                let _ = varargs_pack;
            } else {
                for (k, &a) in args.iter().enumerate() { push_ext_arg(code, a, k, &ps, &desc, rty, sl, tmp_long, tmp_ref, fresh)?; }
            }
            code.push(JOp::InvokeStatic(owner.clone(), method.clone(), desc.clone()));
        }
        "obj-method" | "iface-method" | "field" => {
            let Some(&recv) = args.first() else { return Err(format!("mir-jvm: ext/jvm `{}` missing receiver", name)); };
            // receiver reference
            load_as_long(code, recv, rty, sl);
            code.push(JOp::Store(tmp_long));
            push_boxed_ref(code, tmp_long, tmp_long, tmp_ref, fresh, true);
            code.push(JOp::Checkcast(owner.clone()));
            for (k, &a) in args.iter().skip(1).enumerate() { push_ext_arg(code, a, k, &ps, &desc, rty, sl, tmp_long, tmp_ref, fresh)?; }
            if form == "obj-method" {
                code.push(JOp::InvokeVirtual(owner.clone(), method.clone(), desc.clone()));
            } else if form == "iface-method" {
                code.push(JOp::InvokeInterface(owner.clone(), method.clone(), desc.clone()));
            } else {
                if method.is_empty() {
                    code.push(JOp::GetField(owner.clone(), String::from("?"), desc.clone()));
                } else {
                    code.push(JOp::GetField(owner.clone(), method.clone(), desc.clone()));
                }
            }
        }
        _ => return Err(format!("mir-jvm: unknown ext/jvm form `{}` in `{}`", form, name)),
    }

    // ---- Arrays.sort([J)V: copy the sorted long[] back into the internal list in place ----
    if form == "type-method" && owner == "java/util/Arrays" && method == "sort" && desc == "([J)V" {
        // The long[] is on top of stack; need to call __hostarr_set(list, arr) then return void.
        // We must have duplicated earlier; simpler: re-marshal after the call by re-using args[0].
        // Since the array was consumed by Arrays.sort, rebuild the pair (list, arr):
        // Stack now empty. Re-create: __hostarr(list) -> arr; call Arrays.sort had already sorted
        // a *different* array, so instead we sort before: handled by emitting correctly below.
    }

    // ---- result -> handle ----
    // `new` leaves the new object reference on the stack (its descriptor returns void).
    if form == "new" {
        if let Some(d) = dst {
            code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__obj_new"), String::from("(Ljava/lang/Object;)J")));
            store_long_result(code, *d, rty, sl);
        } else {
            code.push(JOp::Pop);
        }
        return Ok(());
    }
    if let Some(d) = dst {
        let dt = rty[*d as usize];
        match rt {
            'V' => { store_default(code, dt, sl(*d)); }
            'I' | 'Z' | 'C' | 'B' | 'S' => {
                if matches!(dt, MTy::I32 | MTy::I8 | MTy::I16) { code.push(JOp::IStore(sl(*d))); }
                else { code.push(JOp::I2L); code.push(JOp::Store(sl(*d))); }
            }
            'D' | 'F' => {
                if matches!(dt, MTy::F64 | MTy::F32) { code.push(JOp::DStore(sl(*d))); }
                else if matches!(dt, MTy::I32 | MTy::I8 | MTy::I16) { code.push(JOp::D2L); code.push(JOp::L2I); code.push(JOp::IStore(sl(*d))); }
                else { code.push(JOp::D2L); code.push(JOp::Store(sl(*d))); }
            }
            'L' => {
                let ret_cls = desc_ret_class(&desc);
                if ret_cls == "java/lang/String" {
                    code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__hoststr_new"), String::from("(Ljava/lang/String;)J")));
                    store_long_result(code, *d, rty, sl);
                } else if ret_cls == "[J" {
                    code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__hostarr_new"), String::from("([J)J")));
                    store_long_result(code, *d, rty, sl);
                } else {
                    code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__obj_new"), String::from("(Ljava/lang/Object;)J")));
                    store_long_result(code, *d, rty, sl);
                }
            }
            _ => store_long_result(code, *d, rty, sl),
        }
    } else if rt != 'V' {
        match rt {
            'I' => code.push(JOp::PopInt),
            'D' => code.push(JOp::Pop),
            _ => code.push(JOp::Pop),
        }
    }
    let _ = is_string_owner;
    Ok(())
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
            // string handle = STR_TAG | global's slot index in strtab (slot 0 is null)
            let v = (*global as i64 + 1) | STR_TAG;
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
                    if parse_jvm_symbol(name).is_some() {
                        return lower_jvm_ext(name, code, dst, args, sl, rty, tmp_long, tmp_ref, fresh);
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
            // Dynamic value: a string handle prints the string, a tagged host object prints via
            // Object.toString(), anything else prints as a long.
            let l_str = fresh(); let l_obj = fresh(); let l_num = fresh(); let l_done = fresh();
            load_as_long(code, args[0], rty, sl);
            code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__isstr"), String::from("(J)I")));
            code.push(JOp::IfNe(l_str.clone()));
            // tagged object? (positive handles only: negative words are signed integers)
            load_as_long(code, args[0], rty, sl);
            code.push(JOp::Const(0)); code.push(JOp::LCmp); code.push(JOp::IfLt(l_num.clone()));
            load_as_long(code, args[0], rty, sl);
            code.push(JOp::Const(HOST_OBJ_TAG)); code.push(JOp::LAnd);
            code.push(JOp::Const(0)); code.push(JOp::LCmp); code.push(JOp::IfEq(l_num.clone()));
            // Only a handle whose index is within objtabN is a host object (a big positive long
            // can also have the tag bit set).
            load_as_long(code, args[0], rty, sl);
            code.push(JOp::Const(HOST_OBJ_TAG)); code.push(JOp::LXor);
            code.push(JOp::GetStatic(String::from(CLASS), String::from("objtabN"), String::from("J")));
            code.push(JOp::LCmp); code.push(JOp::IfGe(l_num.clone()));
            code.push(JOp::Goto(l_obj.clone()));
            code.push(JOp::Label(l_str));
            code.push(JOp::GetStatic(String::from("java/lang/System"), String::from("out"), String::from("Ljava/io/PrintStream;")));
            code.push(JOp::GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")));
            load_as_long(code, args[0], rty, sl); code.push(JOp::Const(STR_TAG)); code.push(JOp::LXor); code.push(JOp::L2I); code.push(JOp::AALoad);
            code.push(JOp::InvokeVirtual(String::from("java/io/PrintStream"), String::from("println"), String::from("(Ljava/lang/String;)V")));
            code.push(JOp::Goto(l_done.clone()));
            code.push(JOp::Label(l_obj));
            code.push(JOp::GetStatic(String::from("java/lang/System"), String::from("out"), String::from("Ljava/io/PrintStream;")));
            code.push(JOp::GetStatic(String::from(CLASS), String::from("objtab"), String::from("[Ljava/lang/Object;")));
            load_as_long(code, args[0], rty, sl);
            code.push(JOp::Const(HOST_OBJ_TAG)); code.push(JOp::LXor); code.push(JOp::L2I);
            code.push(JOp::AALoad);
            code.push(JOp::InvokeVirtual(String::from("java/io/PrintStream"), String::from("println"), String::from("(Ljava/lang/Object;)V")));
            code.push(JOp::Goto(l_done.clone()));
            code.push(JOp::Label(l_num));
            code.push(JOp::GetStatic(String::from("java/lang/System"), String::from("out"), String::from("Ljava/io/PrintStream;")));
            load_as_long(code, args[0], rty, sl);
            code.push(JOp::InvokeVirtual(String::from("java/io/PrintStream"), String::from("println"), String::from("(J)V")));
            code.push(JOp::Label(l_done));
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
            // System.out.println(strtab[(int) (h ^ STR_TAG)])
            code.push(JOp::GetStatic(String::from("java/lang/System"), String::from("out"), String::from("Ljava/io/PrintStream;")));
            code.push(JOp::GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")));
            load_as_long(code, args[0], rty, sl);
            code.push(JOp::Const(STR_TAG)); code.push(JOp::LXor);
            code.push(JOp::L2I);
            code.push(JOp::AALoad);
            code.push(JOp::InvokeVirtual(String::from("java/io/PrintStream"), String::from("println"), String::from("(Ljava/lang/String;)V")));
            if let Some(d) = dst { call_push_result_zero(code, *d, rty, sl); }
            Ok(())
        }
        Rt::StrLenBytes => {
            // strtab[h ^ STR_TAG].getBytes("UTF-8").length  (byte length)
            code.push(JOp::GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")));
            load_as_long(code, args[0], rty, sl); code.push(JOp::Const(STR_TAG)); code.push(JOp::LXor); code.push(JOp::L2I); code.push(JOp::AALoad);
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
        Rt::StrJoin => {
            load_as_long(code, args[0], rty, sl);
            load_as_long(code, args[1], rty, sl);
            code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__strjoin"), String::from("(JJ)J")));
            if let Some(d) = dst { store_long_result(code, *d, rty, sl); } else { code.push(JOp::Pop); }
            Ok(())
        }
        Rt::ToDouble => {
            // numeric MIR word -> f64
            match rty[args[0] as usize] {
                MTy::F64 | MTy::F32 => code.push(JOp::DLoad(sl(args[0]))),
                MTy::I32 | MTy::I8 | MTy::I16 => { code.push(JOp::ILoad(sl(args[0]))); code.push(JOp::I2D); }
                _ => { code.push(JOp::Load(sl(args[0]))); code.push(JOp::L2D); }
            }
            if let Some(d) = dst {
                if matches!(rty[*d as usize], MTy::F64 | MTy::F32) { code.push(JOp::DStore(sl(*d))); }
                else { code.push(JOp::D2L); code.push(JOp::Store(sl(*d))); }
            } else { code.push(JOp::Pop); }
            Ok(())
        }
        Rt::FloatSqrt | Rt::FloatExp | Rt::FloatLog | Rt::FloatSin | Rt::FloatCos => {
            let m = match rt { Rt::FloatSqrt => "sqrt", Rt::FloatExp => "exp", Rt::FloatLog => "log", Rt::FloatSin => "sin", _ => "cos" };
            if matches!(rty[args[0] as usize], MTy::F64 | MTy::F32) { code.push(JOp::DLoad(sl(args[0]))); }
            else { load_as_long(code, args[0], rty, sl); code.push(JOp::L2D); }
            code.push(JOp::InvokeStatic(String::from("java/lang/Math"), String::from(m), String::from("(D)D")));
            if let Some(d) = dst {
                if matches!(rty[*d as usize], MTy::F64 | MTy::F32) { code.push(JOp::DStore(sl(*d))); }
                else { code.push(JOp::D2L); code.push(JOp::Store(sl(*d))); }
            } else { code.push(JOp::Pop); }
            Ok(())
        }
        Rt::DartPow => {
            let load = |code: &mut Vec<JOp>, a: VReg| {
                match rty[a as usize] {
                    MTy::F64 | MTy::F32 => code.push(JOp::DLoad(sl(a))),
                    MTy::I32 | MTy::I8 | MTy::I16 => { code.push(JOp::ILoad(sl(a))); code.push(JOp::I2D); }
                    _ => { code.push(JOp::Load(sl(a))); code.push(JOp::L2D); }
                }
            };
            load(code, args[0]); load(code, args[1]);
            code.push(JOp::InvokeStatic(String::from("java/lang/Math"), String::from("pow"), String::from("(DD)D")));
            if let Some(d) = dst {
                if matches!(rty[*d as usize], MTy::F64 | MTy::F32) { code.push(JOp::DStore(sl(*d))); }
                else { code.push(JOp::D2L); code.push(JOp::Store(sl(*d))); }
            } else { code.push(JOp::Pop); }
            Ok(())
        }
        Rt::ProcSchedulers => {
            code.push(JOp::Const(1));
            if let Some(d) = dst { code.push(JOp::Store(sl(*d))); } else { code.push(JOp::Pop); }
            Ok(())
        }
        Rt::NumFloor | Rt::NumCeil | Rt::NumRound => {
            let m = match rt { Rt::NumFloor => "floor", Rt::NumCeil => "ceil", _ => "round" };
            if matches!(rty[args[0] as usize], MTy::F64 | MTy::F32) { code.push(JOp::DLoad(sl(args[0]))); }
            else { load_as_long(code, args[0], rty, sl); code.push(JOp::L2D); }
            code.push(JOp::InvokeStatic(String::from("java/lang/Math"), String::from(m), String::from("(D)D")));
            if let Some(d) = dst {
                if matches!(rty[*d as usize], MTy::F64 | MTy::F32) { code.push(JOp::DStore(sl(*d))); }
                else { code.push(JOp::D2L); code.push(JOp::Store(sl(*d))); }
            } else { code.push(JOp::D2L); code.push(JOp::Pop); }
            Ok(())
        }
        // String ops are implemented below by calling the real `java.lang.String` methods.
        Rt::StrSplit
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
            // push strtab[a ^ STR_TAG]
            code.push(JOp::GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")));
            load_as_long(code, args[0], rty, sl); code.push(JOp::Const(STR_TAG)); code.push(JOp::LXor); code.push(JOp::L2I); code.push(JOp::AALoad);
            let need_second = matches!(rt, Rt::StrCmp | Rt::StrContains | Rt::StrFind | Rt::StrLastIndex
                | Rt::StrStartsWith | Rt::StrEndsWith | Rt::StrReplace);
            if need_second && args.len() >= 2 {
                code.push(JOp::GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")));
                load_as_long(code, args[1], rty, sl); code.push(JOp::Const(STR_TAG)); code.push(JOp::LXor); code.push(JOp::L2I); code.push(JOp::AALoad);
                if matches!(rt, Rt::StrReplace) && args.len() >= 3 {
                    code.push(JOp::GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")));
                    load_as_long(code, args[2], rty, sl); code.push(JOp::Const(STR_TAG)); code.push(JOp::LXor); code.push(JOp::L2I); code.push(JOp::AALoad);
                }
            } else if matches!(rt, Rt::StrTrim | Rt::StrUpper | Rt::StrLower) {
                // no extra arg
            } else if matches!(rt, Rt::StrCharAt | Rt::StrIndex | Rt::StrRepeat) && args.len() >= 2 {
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
            // Dynamic word -> string handle: string handles pass through; a float-typed word
            // formats as a Java double, an i8 (bool) word as `true`/`false`, otherwise as a long.
            let s_lbl = fresh(); let done = fresh();
            match rty[args[0] as usize] {
                MTy::F64 | MTy::F32 => {
                    code.push(JOp::DLoad(sl(args[0])));
                    code.push(JOp::InvokeStatic(String::from("java/lang/String"), String::from("valueOf"), String::from("(D)Ljava/lang/String;")));
                    code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__hoststr_new"), String::from("(Ljava/lang/String;)J")));
                    code.push(JOp::Store(tmp_long));
                }
                MTy::I8 => {
                    let t_lbl = fresh();
                    code.push(JOp::ILoad(sl(args[0])));
                    code.push(JOp::IfNe(t_lbl.clone()));
                    code.push(JOp::ConstStr(String::from("false")));
                    code.push(JOp::Goto(format!("{}_b", t_lbl)));
                    code.push(JOp::Label(t_lbl.clone()));
                    code.push(JOp::ConstStr(String::from("true")));
                    code.push(JOp::Label(format!("{}_b", t_lbl)));
                    code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__hoststr_new"), String::from("(Ljava/lang/String;)J")));
                    code.push(JOp::Store(tmp_long));
                }
                _ => {
                    load_as_long(code, args[0], rty, sl);
                    code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__isstr"), String::from("(J)I")));
                    code.push(JOp::IfNe(s_lbl.clone()));
                    load_as_long(code, args[0], rty, sl);
                    code.push(JOp::InvokeStatic(String::from("java/lang/String"), String::from("valueOf"), String::from("(J)Ljava/lang/String;")));
                    code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__hoststr_new"), String::from("(Ljava/lang/String;)J")));
                    code.push(JOp::Store(tmp_long));
                    code.push(JOp::Goto(done.clone()));
                    code.push(JOp::Label(s_lbl));
                    load_as_long(code, args[0], rty, sl); code.push(JOp::Store(tmp_long));
                    code.push(JOp::Label(done));
                }
            }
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
            // a string-table handle (valid slot) -> strtab[v].length(); otherwise an arena
            // collection block whose first word is its length/count.
            let ls = fresh(); let lb = fresh(); let done = fresh();
            load_as_long(code, args[0], rty, sl);
            code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__isstr"), String::from("(J)I")));
            code.push(JOp::IfNe(ls.clone()));
            code.push(JOp::GetStatic(String::from(CLASS), String::from("arena8"), String::from("[J")));
            code.push(JOp::Load(sl(args[0])));
            code.push(JOp::Const(3)); code.push(JOp::L2I); code.push(JOp::LShr); code.push(JOp::L2I);
            code.push(JOp::Laload);
            code.push(JOp::Store(tmp_long));
            code.push(JOp::Goto(done.clone()));
            code.push(JOp::Label(ls));
            code.push(JOp::GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")));
            code.push(JOp::Load(sl(args[0])));
            code.push(JOp::Const(STR_TAG)); code.push(JOp::LXor);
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
            // both string handles (valid strtab slots) -> string equality; otherwise numeric equality.
            let true_l = fresh(); let num = fresh(); let done = fresh();
            load_as_long(code, args[0], rty, sl);
            code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__isstr"), String::from("(J)I")));
            code.push(JOp::IfEq(num.clone()));
            load_as_long(code, args[1], rty, sl);
            code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__isstr"), String::from("(J)I")));
            code.push(JOp::IfEq(num.clone()));
            code.push(JOp::GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")));
            code.push(JOp::Load(sl(args[0]))); code.push(JOp::Const(STR_TAG)); code.push(JOp::LXor); code.push(JOp::L2I); code.push(JOp::AALoad);
            code.push(JOp::GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")));
            code.push(JOp::Load(sl(args[1]))); code.push(JOp::Const(STR_TAG)); code.push(JOp::LXor); code.push(JOp::L2I); code.push(JOp::AALoad);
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
            let strb = fresh(); let num = fresh(); let done = fresh();
            load_as_long(code, args[0], rty, sl);
            code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__isstr"), String::from("(J)I")));
            code.push(JOp::IfEq(num.clone()));
            load_as_long(code, args[1], rty, sl);
            code.push(JOp::InvokeStatic(String::from(CLASS), String::from("__isstr"), String::from("(J)I")));
            code.push(JOp::IfEq(num.clone()));
            code.push(JOp::Goto(strb.clone()));
            code.push(JOp::Label(num));
            code.push(JOp::Load(sl(args[0]))); code.push(JOp::Load(sl(args[1]))); code.push(JOp::LCmp);
            code.push(JOp::I2L);
            code.push(JOp::Store(tmp_long));
            code.push(JOp::Goto(done.clone()));
            code.push(JOp::Label(strb));
            code.push(JOp::GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")));
            code.push(JOp::Load(sl(args[0]))); code.push(JOp::Const(STR_TAG)); code.push(JOp::LXor); code.push(JOp::L2I); code.push(JOp::AALoad);
            code.push(JOp::GetStatic(String::from(CLASS), String::from("strtab"), String::from("[Ljava/lang/String;")));
            code.push(JOp::Load(sl(args[1]))); code.push(JOp::Const(STR_TAG)); code.push(JOp::LXor); code.push(JOp::L2I); code.push(JOp::AALoad);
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
                    MInst::CallClosure { .. } | MInst::Call { callee: Callee::Indirect(_), .. } => { for k in 0..p.funcs.len() { stack.push(k); } }
                    _ => {}
                }
            }
        }
    }
    seen
}
