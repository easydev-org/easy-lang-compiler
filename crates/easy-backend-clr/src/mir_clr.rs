//! **MIR -> CLR** backend (CIL `.il` text → `ilasm` → `.exe`).
//!
//! CIL locals are typed by their declaration, and the arithmetic/comparison opcodes are
//! type-polymorphic on the evaluation stack — so an `MTy::I32` local + `add` is a real int32 add
//! with native wraparound and no `conv.i4/conv.i8` churn. `Gep`/`Load`/`Store` would lower to an
//! `int32[]` arena; the minimal runtime here covers `PrintI64` and direct calls. Anything else
//! returns an error so the pipeline falls back to the legacy SSA->CLR lowering.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use easy_lang_clr_ir::{CilOp, ClrAssembly, ClrMethod};
use easy_lang_mir::ir::*;

const ASSEMBLY: &str = "EasyProgram";
/// Tag bit marking an object handle (index into the static `objtab` array); distinct from string
/// table handles [0, 1024) and small integers.
const HOST_OBJ_TAG: i64 = 0x4000_0000_0000_0000;

/// Compile a MIR program to CIL `.il` text (UTF-8 bytes).
pub fn compile_clr(p: &MProgram) -> Result<Vec<u8>, String> {
    let asm = lower_to_clr_mir(p)?;
    Ok(asm.to_il().into_bytes())
}

/// Resolve foreign symbols: CLR overrides `std/list/sum` with LINQ; every other `std/…` symbol
/// falls back to the portable MIR runtime library. Any remaining symbol (e.g. `ext/clr/...` that
/// this backend doesn't implement, or an unknown target's) is rejected.
pub fn link_for_clr(p: &MProgram) -> Result<MProgram, String> {
    let mut m = p.clone();
    easy_lang_mir::rtlib::resolve_foreign_default(&mut m, &[easy_lang_mir::rtlib::SYM_LIST_SUM]);
    let mut left = easy_lang_mir::rtlib::unresolved_foreign_except(&m, &[easy_lang_mir::rtlib::SYM_LIST_SUM]);
    left.retain(|n| !n.starts_with("ext/clr/"));
    if !left.is_empty() {
        return Err(format!("program uses foreign symbols not supported by this target: [{}]", left.join(", ")));
    }
    easy_lang_mir::rtlib::link_rtlib(&mut m);
    Ok(m)
}

fn clr_ty(t: MTy) -> &'static str {
    match t {
        MTy::I32 | MTy::I8 | MTy::I16 => "int32",
        MTy::F64 | MTy::F32 => "float64",
        _ => "int64",
    }
}

pub fn lower_to_clr_mir(p: &MProgram) -> Result<ClrAssembly, String> {
    let m = link_for_clr(p)?;
    lower_program(&m)
}


/// Parse a simple CLR foreign-ABI type name (`i64`, `i32`, `f64`, `str`, `void`) or pass through
/// an already-qualified CLR type name.
fn clr_abi_type(t: &str) -> Result<String, String> {
    Ok(match t.trim() {
        "i64" | "long" | "int64" => String::from("int64"),
        "i32" | "int" | "int32" => String::from("int32"),
        "i16" | "int16" => String::from("int16"),
        "i8" | "int8" => String::from("int8"),
        "f64" | "double" | "float64" => String::from("float64"),
        "f32" | "float" | "float32" => String::from("float32"),
        "str" | "string" => String::from("string"),
        "void" => String::from("void"),
        "bool" | "boolean" => String::from("bool"),
        other if other.is_empty() => return Err(String::from("mir-clr: empty foreign type")),
        other => {
            if other.contains('.') || other.contains('[') || other == "object" || other == "!0" || other == "!1" || other.starts_with("class ") {
                String::from(other)
            } else {
                return Err(format!("mir-clr: unknown foreign type `{}`", other));
            }
        }
    })
}

/// Parse an `ext/clr/...` symbol into `(form, owner, method, args, ret)` where `form` is a
/// language-level call shape: `new`, `type-method`, `obj-method`, `iface-method`, `field`,
/// plus value adapters (`box`, `unbox`, `box-str`, `unbox-str`, `list-from-obj`).
/// `owner` is a CLR type name (e.g. `[mscorlib]System.Text.StringBuilder`), `method` the member.
fn parse_clr_symbol(name: &str) -> Option<(String, String, String, Vec<String>, String)> {
    let rest = name.strip_prefix("ext/clr/")?;
    // value adapters: `ext/clr/unbox(i64)i64`
    for f in ["box", "unbox", "box-str", "box-int", "unbox-str", "list-from-obj"] {
        if let Some(tail) = rest.strip_prefix(f) {
            if tail.starts_with('(') {
                return Some((String::from(f), String::new(), String::new(), Vec::new(), String::new()));
            }
        }
    }
    let (form, body) = match rest.split_once('/') {
        Some((f, b)) if matches!(f, "new" | "type-method" | "obj-method" | "iface-method" | "field") => (f.to_string(), b),
        _ => (String::from("static"), rest),
    };
    if form == "new" {
        // `new/<Owner>(args)ret` — owner may contain `::`? no, just a type name
        let lp = body.find('(')?;
        let owner = body[..lp].to_string();
        let desc = &body[lp..];
        let rp = desc.find(')')?;
        let mut args = Vec::new();
        let inside = &desc[1..rp];
        if !inside.trim().is_empty() {
            for a in inside.split(',') { args.push(clr_abi_type(a).ok()?); }
        }
        let ret = clr_abi_type(&desc[rp + 1..]).ok()?;
        return Some((form, owner, String::from(".ctor"), args, ret));
    }
    let lp = body.find('(')?;
    let head = &body[..lp];
    let desc = &body[lp..];
    let rp = desc.find(')')?;
    let mut args = Vec::new();
    let inside = &desc[1..rp];
    if !inside.trim().is_empty() {
        for a in inside.split(',') { args.push(clr_abi_type(a).ok()?); }
    }
    let ret = clr_abi_type(&desc[rp + 1..]).ok()?;
    // legacy `Owner::Method` and new `Owner/Method` both accepted
    let (owner, method) = if let Some((o, m)) = head.rsplit_once('/') {
        (o.to_string(), m.to_string())
    } else if let Some((o, m)) = head.rsplit_once("::") {
        (o.to_string(), m.to_string())
    } else {
        return None;
    };
    Some((form, owner, method, args, ret))
}

/// Parse a CLR foreign symbol `ext/clr/TYPE::METHOD(argtypes)ret` into (type, method, args, ret).
fn parse_clr_foreign(name: &str) -> Result<(String, String, Vec<String>, String), String> {
    let rest = name.strip_prefix("ext/clr/").ok_or_else(|| format!("mir-clr: bad foreign symbol `{}`", name))?;
    let lp = rest.find('(').ok_or_else(|| String::from("mir-clr: bad ext/clr symbol"))?;
    let head = &rest[..lp];
    let rp = rest[lp..].find(')').map(|k| lp + k).ok_or_else(|| String::from("mir-clr: missing right paren"))?;
    let (ty, meth) = head.split_once("::").ok_or_else(|| format!("mir-clr: bad ext/clr symbol `{}` (need Type::Method)", name))?;
    let mut args = Vec::new();
    let inside = &rest[lp + 1..rp];
    if !inside.trim().is_empty() {
        for a in inside.split(',') { args.push(clr_abi_type(a)?); }
    }
    let ret = clr_abi_type(&rest[rp + 1..])?;
    Ok((String::from(ty), String::from(meth), args, ret))
}

fn lower_program(p: &MProgram) -> Result<ClrAssembly, String> {
    let mut methods: Vec<ClrMethod> = Vec::new();
    let reach = mir_reachable(p);
    for (fi, f) in p.funcs.iter().enumerate() {
        if fi != p.entry as usize && !reach.contains(&fi) { continue; }
        methods.push(lower_func(p, f, fi)?);
    }
    if p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i, MInst::CallClosure { .. })))) {
        methods.push(clr_closure_dispatcher(p));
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
    let uses_ext = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(
        i, MInst::Call { callee: Callee::Foreign(n), .. } if n.starts_with("ext/clr/")))));
    let uses_str = uses_ext || !p.globals.is_empty() || p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(
        i, MInst::Call { callee: Callee::Runtime(Rt::StrConcat | Rt::StrLenBytes | Rt::StrCharCount | Rt::StrSlice | Rt::StrEq | Rt::StrToInt | Rt::IntToStr | Rt::StrJoin | Rt::PrintStr | Rt::LenDyn | Rt::KeyEq | Rt::KeyCmp), .. }))));
    let mut static_fields: Vec<(String, String)> = Vec::new();
    let mut cc: Vec<CilOp> = Vec::new();
    if uses_mem {
        static_fields.push((String::from("arena"), String::from("int32[]")));
        static_fields.push((String::from("arena8"), String::from("int64[]")));
        static_fields.push((String::from("arenaTop"), String::from("int64")));
        // arena = new int32[8M] ; arena8 = new int64[2M] ; arenaTop = 1024 (bytes, int64 so it can
        // address beyond 2G)
        cc.push(CilOp::LdcI8(8 * 1024 * 1024)); cc.push(CilOp::ConvI4); cc.push(CilOp::NewarrI4);
        cc.push(CilOp::Stsfld(String::from("int32[] EasyProgram::arena")));
        cc.push(CilOp::LdcI8(2 * 1024 * 1024)); cc.push(CilOp::ConvI4); cc.push(CilOp::NewarrI8);
        cc.push(CilOp::Stsfld(String::from("int64[] EasyProgram::arena8")));
        cc.push(CilOp::LdcI8(1024));
        cc.push(CilOp::Stsfld(String::from("int64 EasyProgram::arenaTop")));
    }
    if uses_str {
        // string handle = int64 index into a static string[] table (strtab).
        static_fields.push((String::from("strtab"), String::from("string[]")));
        static_fields.push((String::from("strtabN"), String::from("int64")));
        cc.push(CilOp::LdcI8(1024)); cc.push(CilOp::ConvI4);
        cc.push(CilOp::NewarrString);
        cc.push(CilOp::Stsfld(String::from("string[] EasyProgram::strtab")));
        cc.push(CilOp::LdcI8(p.globals.len() as i64));
        cc.push(CilOp::Stsfld(String::from("int64 EasyProgram::strtabN")));
        for (gi, g) in p.globals.iter().enumerate() {
            let text = String::from_utf8_lossy(&g.bytes).trim_end_matches('\0').to_string();
            cc.push(CilOp::Ldsfld(String::from("string[] EasyProgram::strtab")));
            cc.push(CilOp::LdcI8(gi as i64));
            cc.push(CilOp::ConvI4);
            cc.push(CilOp::Ldstr(text));
            cc.push(CilOp::StelemRef);
        }
    }
    let uses_printbool = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i,
        MInst::Call { callee: Callee::Runtime(Rt::PrintBool), .. }))));
    if uses_printbool {
        methods.push(clr_printbool_helper());
    }
    // Record marshalling helpers + exposed field-name table when the program has records/objects.
    if !p.fields.is_empty() {
        if !p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i,
            MInst::Load { .. } | MInst::Store { .. } | MInst::Gep { .. }
            | MInst::Call { callee: Callee::Runtime(Rt::Alloc), .. })))) {
            // records imply a writable data segment
            static_fields.push((String::from("arena"), String::from("int32[]")));
            static_fields.push((String::from("arena8"), String::from("int64[]")));
            static_fields.push((String::from("arenaTop"), String::from("int64")));
            cc.push(CilOp::LdcI8(8 * 1024 * 1024)); cc.push(CilOp::ConvI4); cc.push(CilOp::NewarrI4);
            cc.push(CilOp::Stsfld(String::from("int32[] EasyProgram::arena")));
            cc.push(CilOp::LdcI8(2 * 1024 * 1024)); cc.push(CilOp::ConvI4); cc.push(CilOp::NewarrI8);
            cc.push(CilOp::Stsfld(String::from("int64[] EasyProgram::arena8")));
            cc.push(CilOp::LdcI8(1024));
            cc.push(CilOp::Stsfld(String::from("int64 EasyProgram::arenaTop")));
        }
        static_fields.push((String::from("recfields"), String::from("string")));
        cc.push(CilOp::Ldstr(p.fields.join(",")));
        cc.push(CilOp::Stsfld(String::from("string EasyProgram::recfields")));
        let nf = p.fields.len().max(1) as i64;
        methods.push(record_helper_hostrec(nf));
        methods.push(record_helper_hostrec_new(nf));
    }
    if uses_ext {
        static_fields.push((String::from("objtab"), String::from("object[]")));
        static_fields.push((String::from("objtabN"), String::from("int64")));
        cc.push(CilOp::LdcI8(65536)); cc.push(CilOp::ConvI4);
        cc.push(CilOp::Newarr(String::from("object")));
        cc.push(CilOp::Stsfld(String::from("object[] EasyProgram::objtab")));
        cc.push(CilOp::LdcI8(1));
        cc.push(CilOp::Stsfld(String::from("int64 EasyProgram::objtabN")));
        methods.extend(clr_ext_helpers());
    }
    if uses_str {
        // helper methods operating on the string table (signatures use int64 handles)
        methods.push(str_helper_cat());
        methods.push(str_helper_slice());
        methods.push(str_helper_eq());
        methods.push(str_helper_int2str());
        methods.push(str_helper_str2int());
        methods.push(str_helper_strjoin());
        methods.push(str_helper_isstr());
        methods.push(str_helper_grow());
        methods.push(str_helper_hoststr());
        methods.push(str_helper_hoststr_new());
        methods.push(list_helper_hostlist());
        methods.push(list_helper_hostlist_new());
    }
    let uses_exc = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i,
        MInst::Call { callee: Callee::Runtime(Rt::Raise | Rt::ExcPending | Rt::ExcTakeValue | Rt::ExcTakeTag), .. }))));
    if uses_exc {
        static_fields.push((String::from("exc"), String::from("int64[]")));
        cc.push(CilOp::LdcI8(2)); cc.push(CilOp::ConvI4); cc.push(CilOp::NewarrI8);
        cc.push(CilOp::Stsfld(String::from("int64[] EasyProgram::exc")));
    }
    let uses_msg = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i,
        MInst::Call { callee: Callee::Runtime(Rt::MsgSend | Rt::MsgRecv | Rt::MsgRecvTag | Rt::MsgSendTo), .. }))));
    if uses_msg {
        static_fields.push((String::from("mbox"), String::from("int64[]")));
        cc.push(CilOp::LdcI8(3)); cc.push(CilOp::ConvI4); cc.push(CilOp::NewarrI8);
        cc.push(CilOp::Stsfld(String::from("int64[] EasyProgram::mbox")));
    }
    let uses_task = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i,
        MInst::Call { callee: Callee::Runtime(Rt::Spawn | Rt::SpawnArgs | Rt::Await), .. }))));
    let mut instance_fields = Vec::new();
    if uses_task {
        static_fields.push((String::from("tasks"), String::from("class [mscorlib]System.Collections.ArrayList")));
        instance_fields.push((String::from("t_fidx"), String::from("int64")));
        instance_fields.push((String::from("t_args"), String::from("int64[]")));
        instance_fields.push((String::from("t_res"), String::from("int64")));
        instance_fields.push((String::from("t_thread"), String::from("class [mscorlib]System.Threading.Thread")));
        cc.push(CilOp::Newobj(String::from("class [mscorlib]System.Collections.ArrayList::.ctor()")));
        cc.push(CilOp::Stsfld(String::from("class [mscorlib]System.Collections.ArrayList EasyProgram::tasks")));
        methods.push(clr_mir_task_ctor());
        methods.push(clr_mir_task_run(p));
    }
    if uses_mem || uses_str || uses_task || uses_msg || uses_exc {
        cc.push(CilOp::Ret);
        methods.push(ClrMethod {
            name: String::from(".cctor"),
            is_static: true,
            params: Vec::new(),
            ret: String::from("void"),
            max_stack: 8,
            locals: Vec::new(),
            code: cc,
            entry: false,
        });
    }
    let uses_linq = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i,
        MInst::Call { callee: Callee::Foreign(n), .. } if n == easy_lang_mir::rtlib::SYM_LIST_SUM))));
    let mut cexterns = Vec::new();
    if uses_linq {
        methods.push(linq_helper_sum());
        cexterns.push(String::from(".assembly extern System.Core { .publickeytoken = (B7 7A 5C 56 19 34 E0 89) .ver 4:0:0:0 }"));
    }
    // Exports: public static methods named after exported functions so C# callers can invoke
    // `EasyProgram.fN` by its source name. Externally referenced assemblies `[Asm]` are added as
    // `.assembly extern` references (default version 0:0:0:0, no public key token).
    for f in &p.funcs {
        for b in &f.blocks {
            for ins in &b.insts {
                if let MInst::Call { callee: Callee::Foreign(n), .. } = ins {
                    if let Ok((ty, _, _, _)) = parse_clr_foreign(n) {
                        if let Some(r) = ty.strip_prefix('[') {
                            if let Some(end) = r.find(']') {
                                let asm = &r[..end];
                                if asm != "mscorlib" {
                                    let decl = format!(".assembly extern {} {{ .ver 0:0:0:0 }}", asm);
                                    if !cexterns.iter().any(|x| x == &decl) { cexterns.push(decl); }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    for (name, fi) in &p.exports {
        if name == "main" || name == "Main" || methods.iter().any(|m| m.name == *name) { continue; }
        let g = match p.funcs.get(*fi as usize) { Some(g) => g, None => continue };
        let ps: Vec<String> = g.param_tys.iter().map(|t| String::from(clr_ty(*t))).collect();
        let ret = String::from(clr_ty(g.ret_ty));
        let mut code: Vec<CilOp> = Vec::new();
        for (k, _t) in g.param_tys.iter().enumerate() {
            code.push(CilOp::Ldarg(k as u16));
        }
        code.push(CilOp::Call(format!("{} {}::f{}({})", ret, ASSEMBLY, fi, ps.join(", "))));
        code.push(CilOp::Ret);
        // `add` is a CIL instruction, so quote the method name as `'add'` — ilasm accepts it and
        // C# callers still see `EasyProgram.add(...)`.
        let mname = if clr_reserved_word(name) { format!("'{}'", name) } else { name.clone() };
        methods.push(ClrMethod {
            name: mname,
            is_static: true,
            params: ps,
            ret,
            max_stack: 32,
            locals: Vec::new(),
            code,
            entry: false,
        });
    }
    Ok(ClrAssembly {
        name: String::from(ASSEMBLY),
        externs: cexterns,
        methods,
        static_fields,
        instance_fields,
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
    locals.push((String::from("TMPH"), String::from("int64")));
    locals.push((String::from("EXTV"), String::from("int64")));
    locals.push((String::from("CLOCLOP"), String::from("int64")));
    locals.push((String::from("CLOARR"), String::from("int64[]")));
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
            // Division/remainder by zero is DEFINED as 0 on every AOT target; CIL `div`/`rem`
            // would throw DivideByZeroException.
            if matches!(op, MBin::DivS | MBin::DivU | MBin::RemS | MBin::RemU) && tw != W::F {
                let z = fresh(); let done = fresh();
                if tw == W::I32 {
                    code.push(CilOp::Ldloc(lname(*b)));
                    code.push(CilOp::Brtrue(z.clone()));
                    code.push(CilOp::LdcI4(0));
                    code.push(CilOp::Stloc(lname(*dst)));
                    code.push(CilOp::Br(done.clone()));
                    code.push(CilOp::Label(z.clone()));
                } else {
                    code.push(CilOp::Ldloc(lname(*b)));
                    code.push(CilOp::LdcI8(0));
                    code.push(CilOp::Ceq);
                    code.push(CilOp::Brfalse(z.clone()));
                    code.push(CilOp::LdcI8(0));
                    code.push(CilOp::Stloc(lname(*dst)));
                    code.push(CilOp::Br(done.clone()));
                    code.push(CilOp::Label(z.clone()));
                }
                code.push(CilOp::Ldloc(lname(*a)));
                code.push(CilOp::Ldloc(lname(*b)));
                code.push(match op {
                    MBin::DivS | MBin::DivU => CilOp::Div,
                    _ => CilOp::Rem,
                });
                code.push(CilOp::Stloc(lname(*dst)));
                code.push(CilOp::Label(done.clone()));
                return Ok(());
            }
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
            if w_of(*ty) == W::I32 {
                // byte offset -> arena index = addr >> 2 (addr is int64; shift count int32)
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
            } else {
                // 64-bit elements: arena8[addr >> 3]
                code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::arena8")));
                code.push(CilOp::Ldloc(lname(*addr)));
                code.push(CilOp::LdcI4(3)); code.push(CilOp::Shr);
                code.push(CilOp::ConvI4);
                code.push(CilOp::LdelemI8);
                if w(*dst) == W::I32 { code.push(CilOp::ConvI4); }
                code.push(CilOp::Stloc(lname(*dst)));
            }
        }
        MInst::Store { ty, addr, val } => {
            if w_of(*ty) == W::I32 {
                code.push(CilOp::Ldsfld(String::from("int32[] EasyProgram::arena")));
                code.push(CilOp::Ldloc(lname(*addr)));
                code.push(CilOp::LdcI4(2)); code.push(CilOp::Shr);
                code.push(CilOp::ConvI4);
                code.push(CilOp::Ldloc(lname(*val)));
                if w(*val) == W::I64 { code.push(CilOp::ConvI4); }
                code.push(CilOp::StelemI4);
            } else {
                code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::arena8")));
                code.push(CilOp::Ldloc(lname(*addr)));
                code.push(CilOp::LdcI4(3)); code.push(CilOp::Shr);
                code.push(CilOp::ConvI4);
                code.push(CilOp::Ldloc(lname(*val)));
                if w(*val) == W::I32 { code.push(CilOp::ConvI8); }
                code.push(CilOp::StelemI8);
            }
        }
        MInst::AddrOf { dst, global } => {
            // string handle = global's slot index in strtab
            code.push(CilOp::LdcI8(*global as i64));
            if w(*dst) == W::I32 { code.push(CilOp::ConvI4); }
            code.push(CilOp::Stloc(lname(*dst)));
        }
        MInst::FuncAddr { dst, func } => {
            code.push(CilOp::LdcI8(*func as i64));
            code.push(CilOp::Stloc(lname(*dst)));
        }
        MInst::CallClosure { dst, clo, args } => {
            // Closure block: byte offset `clo`; word index in arena8 = clo >> 3:
            //   arena8[idx] = code, arena8[idx+1] = ncaps, arena8[idx+2+i] = cap_i.
            // Build args[] = [caps..., explicit args...], call __clo_call(code, args).
            load_i64(code, *clo, lname, w);
            code.push(CilOp::Stloc(String::from("CLOCLOP")));
            // total = ncaps + args.len()
            code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::arena8")));
            code.push(CilOp::Ldloc(String::from("CLOCLOP")));
            code.push(CilOp::LdcI4(3)); code.push(CilOp::Shr);
            code.push(CilOp::ConvI4);
            code.push(CilOp::LdcI8(1)); code.push(CilOp::ConvI4); code.push(CilOp::Add);
            code.push(CilOp::LdelemI8);
            code.push(CilOp::ConvI4);
            if !args.is_empty() {
                code.push(CilOp::LdcI4(args.len() as i32));
                code.push(CilOp::Add);
            }
            code.push(CilOp::NewarrI8);
            code.push(CilOp::Stloc(String::from("CLOARR")));
            // fill up to 16 captures, guarded by (ncaps > k)
            for k in 0..16usize {
                let skip = fresh();
                code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::arena8")));
                code.push(CilOp::Ldloc(String::from("CLOCLOP")));
                code.push(CilOp::LdcI4(3)); code.push(CilOp::Shr);
                code.push(CilOp::ConvI4);
                code.push(CilOp::LdcI8(1)); code.push(CilOp::ConvI4); code.push(CilOp::Add);
                code.push(CilOp::LdelemI8);
                code.push(CilOp::LdcI8(k as i64));
                code.push(CilOp::Cgt); // ncaps > k
                code.push(CilOp::Brfalse(skip.clone()));
                code.push(CilOp::Ldloc(String::from("CLOARR")));
                code.push(CilOp::LdcI8(k as i64)); code.push(CilOp::ConvI4);
                code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::arena8")));
                code.push(CilOp::Ldloc(String::from("CLOCLOP")));
                code.push(CilOp::LdcI4(3)); code.push(CilOp::Shr);
                code.push(CilOp::ConvI4);
                code.push(CilOp::LdcI8(2 + k as i64)); code.push(CilOp::ConvI4); code.push(CilOp::Add);
                code.push(CilOp::LdelemI8);
                code.push(CilOp::StelemI8);
                code.push(CilOp::Label(skip));
            }
            // explicit args at index ncaps + j
            if !args.is_empty() {
                for (j, &a) in args.iter().enumerate() {
                    code.push(CilOp::Ldloc(String::from("CLOARR")));
                    code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::arena8")));
                    code.push(CilOp::Ldloc(String::from("CLOCLOP")));
                    code.push(CilOp::LdcI4(3)); code.push(CilOp::Shr);
                    code.push(CilOp::ConvI4);
                    code.push(CilOp::LdcI8(1)); code.push(CilOp::ConvI4); code.push(CilOp::Add);
                    code.push(CilOp::LdelemI8);
                    code.push(CilOp::ConvI4);
                    if j > 0 { code.push(CilOp::LdcI4(j as i32)); code.push(CilOp::Add); }
                    load_i64(code, a, lname, w);
                    code.push(CilOp::StelemI8);
                }
            }
            // call __clo_call(code, arr)
            code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::arena8")));
            code.push(CilOp::Ldloc(String::from("CLOCLOP")));
            code.push(CilOp::LdcI4(3)); code.push(CilOp::Shr);
            code.push(CilOp::ConvI4);
            code.push(CilOp::LdelemI8);
            code.push(CilOp::Ldloc(String::from("CLOARR")));
            code.push(CilOp::Call(String::from("int64 EasyProgram::__clo_call(int64, int64[])")));
            match dst {
                Some(d) => {
                    if w(*d) == W::I32 { code.push(CilOp::ConvI4); }
                    code.push(CilOp::Stloc(lname(*d)));
                }
                None => code.push(CilOp::Pop),
            }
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
                // top = (arenaTop + 7) & ~7 ; arenaTop = top + size ; result = top
                // Stack: push top, dup (copies int64), add size, store arenaTop, keep top as result.
                code.push(CilOp::Ldsfld(String::from("int64 EasyProgram::arenaTop")));
                code.push(CilOp::LdcI8(7)); code.push(CilOp::Add);
                code.push(CilOp::LdcI8(-8)); code.push(CilOp::And);
                code.push(CilOp::Dup);
                code.push(CilOp::Ldloc(lname(args[0])));
                if w(args[0]) == W::I32 { code.push(CilOp::ConvI8); }
                code.push(CilOp::Add);
                code.push(CilOp::Stsfld(String::from("int64 EasyProgram::arenaTop")));
                if let Some(d) = dst {
                    if w(*d) == W::I32 { code.push(CilOp::ConvI4); }
                    code.push(CilOp::Stloc(lname(*d)));
                } else {
                    code.push(CilOp::Pop);
                }
            }
            Callee::Runtime(Rt::Tick) => {}
            Callee::Runtime(Rt::GcCompact) => {
                code.push(CilOp::LdcI8(0));
                if let Some(d) = dst {
                    if w(*d) == W::I32 { code.push(CilOp::ConvI4); }
                    code.push(CilOp::Stloc(lname(*d)));
                } else { code.push(CilOp::Pop); }
            }
            Callee::Runtime(Rt::PrintF64) => {
                code.push(CilOp::Ldloc(lname(args[0])));
                code.push(CilOp::Call(String::from("void [mscorlib]System.Console::WriteLine(float64)")));
                if let Some(d) = dst {
                    code.push(CilOp::LdcI8(0));
                    if w(*d) == W::I32 { code.push(CilOp::ConvI4); }
                    code.push(CilOp::Stloc(lname(*d)));
                }
            }
            Callee::Runtime(Rt::PrintVal) => {
                // PrintVal is a void runtime call: push the word and call WriteLine(int64), then
                // push the (zero) result only when the MIR instruction expects one.
                push_handle(code, args[0], lname, w);
                code.push(CilOp::Call(String::from("void [mscorlib]System.Console::WriteLine(int64)")));
                if let Some(d) = dst { code.push(CilOp::LdcI8(0)); code.push(CilOp::Stloc(lname(*d))); }
            }
            Callee::Runtime(Rt::PrintBool) => {
                // Console.WriteLine(v != 0 ? "true" : "false") via a helper.
                push_handle(code, args[0], lname, w);
                code.push(CilOp::Call(String::from("int64 EasyProgram::__printbool(int64)")));
                if let Some(d) = dst { code.push(CilOp::LdcI8(0)); if w(*d) == W::I32 { code.push(CilOp::ConvI4); } code.push(CilOp::Stloc(lname(*d))); } else { code.push(CilOp::Pop); }
            }
            Callee::Runtime(Rt::PrintStr) => {
                code.push(CilOp::Ldsfld(String::from("string[] EasyProgram::strtab")));
                code.push(CilOp::Ldloc(lname(args[0])));
                if w(args[0]) == W::I32 { code.push(CilOp::ConvI8); }
                code.push(CilOp::ConvI4);
                code.push(CilOp::LdelemRef);
                code.push(CilOp::Call(String::from("void [mscorlib]System.Console::WriteLine(string)")));
                if let Some(d) = dst {
                    code.push(CilOp::LdcI8(0));
                    if w(*d) == W::I32 { code.push(CilOp::ConvI4); }
                    code.push(CilOp::Stloc(lname(*d)));
                }
            }
            Callee::Runtime(Rt::StrLenBytes) => {
                // Encoding.UTF8.GetByteCount(strtab[h])
                code.push(CilOp::Call(String::from("class [mscorlib]System.Text.Encoding [mscorlib]System.Text.Encoding::get_UTF8()")));
                code.push(CilOp::Ldsfld(String::from("string[] EasyProgram::strtab")));
                code.push(CilOp::Ldloc(lname(args[0])));
                if w(args[0]) == W::I32 { code.push(CilOp::ConvI8); }
                code.push(CilOp::ConvI4);
                code.push(CilOp::LdelemRef);
                code.push(CilOp::Callvirt(String::from("int32 [mscorlib]System.Text.Encoding::GetByteCount(string)")));
                code.push(CilOp::ConvI8);
                if let Some(d) = dst {
                    if w(*d) == W::I32 { code.push(CilOp::ConvI4); }
                    code.push(CilOp::Stloc(lname(*d)));
                } else { code.push(CilOp::Pop); }
            }
            Callee::Runtime(Rt::StrCharCount) => {
                code.push(CilOp::Ldsfld(String::from("string[] EasyProgram::strtab")));
                code.push(CilOp::Ldloc(lname(args[0])));
                if w(args[0]) == W::I32 { code.push(CilOp::ConvI8); }
                code.push(CilOp::ConvI4);
                code.push(CilOp::LdelemRef);
                code.push(CilOp::Callvirt(String::from("int32 [mscorlib]System.String::get_Length()")));
                code.push(CilOp::ConvI8);
                if let Some(d) = dst {
                    if w(*d) == W::I32 { code.push(CilOp::ConvI4); }
                    code.push(CilOp::Stloc(lname(*d)));
                } else { code.push(CilOp::Pop); }
            }
            Callee::Runtime(Rt::StrConcat) => {
                push_handle(code, args[0], lname, w);
                push_handle(code, args[1], lname, w);
                code.push(CilOp::Call(String::from("int64 EasyProgram::__strcat(int64, int64)")));
                if let Some(d) = dst { store_handle(code, *d, lname, w); } else { code.push(CilOp::Pop); }
            }
            Callee::Runtime(Rt::StrJoin) => {
                push_handle(code, args[0], lname, w);
                push_handle(code, args[1], lname, w);
                code.push(CilOp::Call(String::from("int64 EasyProgram::__strjoin(int64, int64)")));
                if let Some(d) = dst { store_handle(code, *d, lname, w); } else { code.push(CilOp::Pop); }
            }
            Callee::Runtime(Rt::StrSlice) => {
                push_handle(code, args[0], lname, w);
                push_handle(code, args[1], lname, w);
                push_handle(code, args[2], lname, w);
                code.push(CilOp::Call(String::from("int64 EasyProgram::__strslice(int64, int64, int64)")));
                if let Some(d) = dst { store_handle(code, *d, lname, w); } else { code.push(CilOp::Pop); }
            }
            Callee::Runtime(Rt::LenDyn) => {
                // value < 1024 -> string handle (strtab[v] UTF-8 byte length); otherwise an arena
                // collection block whose first word is its length/count.
                let ls = fresh(); let done = fresh();
                code.push(CilOp::Ldloc(lname(args[0])));
                if w(args[0]) == W::I32 { code.push(CilOp::ConvI8); }
                code.push(CilOp::LdcI8(1024));
                code.push(CilOp::Clt);
                code.push(CilOp::Brtrue(ls.clone()));
                code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::arena8")));
                code.push(CilOp::Ldloc(lname(args[0])));
                if w(args[0]) == W::I32 { code.push(CilOp::ConvI8); }
                code.push(CilOp::LdcI4(3)); code.push(CilOp::Shr); code.push(CilOp::ConvI4);
                code.push(CilOp::LdelemI8);
                code.push(CilOp::Stloc(String::from("TMPH")));
                code.push(CilOp::Br(done.clone()));
                code.push(CilOp::Label(ls.clone()));
                code.push(CilOp::Call(String::from("class [mscorlib]System.Text.Encoding [mscorlib]System.Text.Encoding::get_UTF8()")));
                code.push(CilOp::Ldsfld(String::from("string[] EasyProgram::strtab")));
                code.push(CilOp::Ldloc(lname(args[0])));
                if w(args[0]) == W::I32 { code.push(CilOp::ConvI8); }
                code.push(CilOp::ConvI4); code.push(CilOp::LdelemRef);
                code.push(CilOp::Callvirt(String::from("int32 [mscorlib]System.Text.Encoding::GetByteCount(string)")));
                code.push(CilOp::ConvI8);
                code.push(CilOp::Stloc(String::from("TMPH")));
                code.push(CilOp::Label(done.clone()));
                code.push(CilOp::Ldloc(String::from("TMPH")));
                if let Some(d) = dst {
                    if w(*d) == W::I32 { code.push(CilOp::ConvI4); }
                    code.push(CilOp::Stloc(lname(*d)));
                } else { code.push(CilOp::Pop); }
            }
            Callee::Runtime(Rt::KeyEq) => {
                // both string handles (< 1024) -> string equality; otherwise numeric equality.
                let num = fresh(); let done = fresh();
                code.push(CilOp::Ldloc(lname(args[0])));
                if w(args[0]) == W::I32 { code.push(CilOp::ConvI8); }
                code.push(CilOp::LdcI8(1024)); code.push(CilOp::Clt);
                code.push(CilOp::Brfalse(num.clone()));
                code.push(CilOp::Ldloc(lname(args[1])));
                if w(args[1]) == W::I32 { code.push(CilOp::ConvI8); }
                code.push(CilOp::LdcI8(1024)); code.push(CilOp::Clt);
                code.push(CilOp::Brfalse(num.clone()));
                push_handle(code, args[0], lname, w);
                push_handle(code, args[1], lname, w);
                code.push(CilOp::Call(String::from("int64 EasyProgram::__streq(int64, int64)")));
                code.push(CilOp::Stloc(String::from("TMPH")));
                code.push(CilOp::Br(done.clone()));
                code.push(CilOp::Label(num.clone()));
                code.push(CilOp::Ldloc(lname(args[0])));
                if w(args[0]) == W::I32 { code.push(CilOp::ConvI8); }
                code.push(CilOp::Ldloc(lname(args[1])));
                if w(args[1]) == W::I32 { code.push(CilOp::ConvI8); }
                code.push(CilOp::Ceq);
                let isone = fresh();
                code.push(CilOp::Brtrue(isone.clone()));
                code.push(CilOp::LdcI8(0)); code.push(CilOp::Stloc(String::from("TMPH")));
                code.push(CilOp::Br(done.clone()));
                code.push(CilOp::Label(isone));
                code.push(CilOp::LdcI8(1)); code.push(CilOp::Stloc(String::from("TMPH")));
                code.push(CilOp::Label(done.clone()));
                code.push(CilOp::Ldloc(String::from("TMPH")));
                if let Some(d) = dst { store_handle(code, *d, lname, w); } else { code.push(CilOp::Pop); }
            }
            Callee::Runtime(Rt::KeyCmp) => {
                let lt = fresh(); let gt = fresh(); let done = fresh();
                code.push(CilOp::Ldloc(lname(args[0])));
                if w(args[0]) == W::I32 { code.push(CilOp::ConvI8); }
                code.push(CilOp::Ldloc(lname(args[1])));
                if w(args[1]) == W::I32 { code.push(CilOp::ConvI8); }
                code.push(CilOp::Clt);
                code.push(CilOp::Brtrue(lt.clone()));
                code.push(CilOp::Ldloc(lname(args[0])));
                if w(args[0]) == W::I32 { code.push(CilOp::ConvI8); }
                code.push(CilOp::Ldloc(lname(args[1])));
                if w(args[1]) == W::I32 { code.push(CilOp::ConvI8); }
                code.push(CilOp::Cgt);
                code.push(CilOp::Brtrue(gt.clone()));
                code.push(CilOp::LdcI8(0)); code.push(CilOp::Stloc(String::from("TMPH")));
                code.push(CilOp::Br(done.clone()));
                code.push(CilOp::Label(lt.clone()));
                code.push(CilOp::LdcI8(-1)); code.push(CilOp::Stloc(String::from("TMPH")));
                code.push(CilOp::Br(done.clone()));
                code.push(CilOp::Label(gt.clone()));
                code.push(CilOp::LdcI8(1)); code.push(CilOp::Stloc(String::from("TMPH")));
                code.push(CilOp::Label(done.clone()));
                code.push(CilOp::Ldloc(String::from("TMPH")));
                if let Some(d) = dst {
                    if w(*d) == W::I32 { code.push(CilOp::ConvI4); }
                    code.push(CilOp::Stloc(lname(*d)));
                } else { code.push(CilOp::Pop); }
            }
            Callee::Runtime(Rt::StrEq) => {
                push_handle(code, args[0], lname, w);
                push_handle(code, args[1], lname, w);
                code.push(CilOp::Call(String::from("int64 EasyProgram::__streq(int64, int64)")));
                if let Some(d) = dst { store_handle(code, *d, lname, w); } else { code.push(CilOp::Pop); }
            }
            Callee::Runtime(Rt::IntToStr) => {
                push_handle(code, args[0], lname, w);
                code.push(CilOp::Call(String::from("int64 EasyProgram::__int2str(int64)")));
                if let Some(d) = dst { store_handle(code, *d, lname, w); } else { code.push(CilOp::Pop); }
            }
            Callee::Runtime(Rt::StrToInt) => {
                push_handle(code, args[0], lname, w);
                code.push(CilOp::Call(String::from("int64 EasyProgram::__str2int(int64)")));
                if let Some(d) = dst { store_handle(code, *d, lname, w); } else { code.push(CilOp::Pop); }
            }
            Callee::Runtime(Rt::SpawnArgs) => {
                // task = new EasyProgram(); t_fidx = args[0]; t_args = new int64[6]{args[2..8]};
                // thread = new Thread(new ThreadStart(task.Run)); start; tasks.Add(task); dst = handle
                code.push(CilOp::Ldsfld(String::from("class [mscorlib]System.Collections.ArrayList EasyProgram::tasks")));
                code.push(CilOp::Callvirt(String::from("int32 [mscorlib]System.Collections.ArrayList::get_Count()")));
                code.push(CilOp::ConvI8);
                code.push(CilOp::Stloc(String::from("TMPH")));
                code.push(CilOp::Ldsfld(String::from("class [mscorlib]System.Collections.ArrayList EasyProgram::tasks")));
                code.push(CilOp::Newobj(String::from("EasyProgram::.ctor()")));
                code.push(CilOp::Dup);
                code.push(CilOp::Ldloc(lname(args[0])));
                if w(args[0]) == W::I32 { code.push(CilOp::ConvI8); }
                code.push(CilOp::Stfld(String::from("int64 EasyProgram::t_fidx")));
                code.push(CilOp::Dup);
                code.push(CilOp::LdcI8(6)); code.push(CilOp::ConvI4); code.push(CilOp::NewarrI8);
                for k in 0..6usize {
                    code.push(CilOp::Dup);
                    code.push(CilOp::LdcI8(k as i64)); code.push(CilOp::ConvI4);
                    if let Some(&a) = args.get(2 + k) {
                        code.push(CilOp::Ldloc(lname(a)));
                        if w(a) == W::I32 { code.push(CilOp::ConvI8); }
                    } else { code.push(CilOp::LdcI8(0)); }
                    code.push(CilOp::StelemI8);
                }
                code.push(CilOp::Stfld(String::from("int64[] EasyProgram::t_args")));
                code.push(CilOp::Dup);
                code.push(CilOp::Dup);
                code.push(CilOp::LdftnInstance(String::from("instance void EasyProgram::Run()")));
                code.push(CilOp::Newobj(String::from("[mscorlib]System.Threading.ThreadStart::.ctor(object, native int)")));
                code.push(CilOp::Newobj(String::from("[mscorlib]System.Threading.Thread::.ctor(class [mscorlib]System.Threading.ThreadStart)")));
                code.push(CilOp::Dup);
                code.push(CilOp::Callvirt(String::from("void [mscorlib]System.Threading.Thread::Start()")));
                code.push(CilOp::Stfld(String::from("class [mscorlib]System.Threading.Thread EasyProgram::t_thread")));
                code.push(CilOp::Callvirt(String::from("int32 [mscorlib]System.Collections.ArrayList::Add(object)")));
                code.push(CilOp::Pop);
                code.push(CilOp::Ldloc(String::from("TMPH")));
                if let Some(d) = dst {
                    if w(*d) == W::I32 { code.push(CilOp::ConvI4); }
                    code.push(CilOp::Stloc(lname(*d)));
                } else { code.push(CilOp::Pop); }
            }
            Callee::Runtime(Rt::Await) => {
                // task = (EasyProgram)tasks[(int)h]; task.t_thread.Join(); dst = task.t_res
                code.push(CilOp::Ldsfld(String::from("class [mscorlib]System.Collections.ArrayList EasyProgram::tasks")));
                code.push(CilOp::Ldloc(lname(args[0])));
                if w(args[0]) == W::I32 { code.push(CilOp::ConvI8); }
                code.push(CilOp::ConvI4);
                code.push(CilOp::Callvirt(String::from("object [mscorlib]System.Collections.ArrayList::get_Item(int32)")));
                code.push(CilOp::Castclass(String::from("EasyProgram")));
                code.push(CilOp::Dup);
                code.push(CilOp::Ldfld(String::from("class [mscorlib]System.Threading.Thread EasyProgram::t_thread")));
                code.push(CilOp::Callvirt(String::from("void [mscorlib]System.Threading.Thread::Join()")));
                code.push(CilOp::Ldfld(String::from("int64 EasyProgram::t_res")));
                if let Some(d) = dst {
                    if w(*d) == W::I32 { code.push(CilOp::ConvI4); }
                    code.push(CilOp::Stloc(lname(*d)));
                } else { code.push(CilOp::Pop); }
            }
            Callee::Runtime(Rt::Raise) => {
                code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::exc")));
                code.push(CilOp::LdcI8(0)); code.push(CilOp::ConvI4);
                code.push(CilOp::Ldloc(lname(args[0])));
                if w(args[0]) == W::I32 { code.push(CilOp::ConvI8); }
                code.push(CilOp::StelemI8);
                code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::exc")));
                code.push(CilOp::LdcI8(1)); code.push(CilOp::ConvI4);
                code.push(CilOp::Ldloc(lname(args[1])));
                if w(args[1]) == W::I32 { code.push(CilOp::ConvI8); }
                code.push(CilOp::StelemI8);
            }
            Callee::Runtime(Rt::ExcPending) => {
                // pending when either the value word or the tag word is non-zero
                let one = fresh(); let done = format!("{}_d", one);
                code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::exc")));
                code.push(CilOp::LdcI8(0)); code.push(CilOp::ConvI4); code.push(CilOp::LdelemI8);
                code.push(CilOp::LdcI8(0)); code.push(CilOp::Ceq);
                code.push(CilOp::Brfalse(one.clone()));
                code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::exc")));
                code.push(CilOp::LdcI8(1)); code.push(CilOp::ConvI4); code.push(CilOp::LdelemI8);
                code.push(CilOp::LdcI8(0)); code.push(CilOp::Ceq);
                code.push(CilOp::Brfalse(one.clone()));
                code.push(CilOp::LdcI8(0)); code.push(CilOp::Stloc(String::from("TMPH")));
                code.push(CilOp::Br(done.clone()));
                code.push(CilOp::Label(one.clone()));
                code.push(CilOp::LdcI8(1)); code.push(CilOp::Stloc(String::from("TMPH")));
                code.push(CilOp::Label(done.clone()));
                code.push(CilOp::Ldloc(String::from("TMPH")));
                if let Some(d) = dst {
                    if w(*d) == W::I32 { code.push(CilOp::ConvI4); }
                    code.push(CilOp::Stloc(lname(*d)));
                } else { code.push(CilOp::Pop); }
            }
            Callee::Runtime(Rt::ExcTakeValue) => {
                code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::exc")));
                code.push(CilOp::LdcI8(0)); code.push(CilOp::ConvI4); code.push(CilOp::LdelemI8);
                code.push(CilOp::Stloc(String::from("TMPH")));
                code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::exc")));
                code.push(CilOp::LdcI8(0)); code.push(CilOp::ConvI4); code.push(CilOp::LdcI8(0)); code.push(CilOp::StelemI8);
                code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::exc")));
                code.push(CilOp::LdcI8(1)); code.push(CilOp::ConvI4); code.push(CilOp::LdcI8(0)); code.push(CilOp::StelemI8);
                code.push(CilOp::Ldloc(String::from("TMPH")));
                if let Some(d) = dst {
                    if w(*d) == W::I32 { code.push(CilOp::ConvI4); }
                    code.push(CilOp::Stloc(lname(*d)));
                } else { code.push(CilOp::Pop); }
            }
            Callee::Runtime(Rt::ExcTakeTag) => {
                code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::exc")));
                code.push(CilOp::LdcI8(1)); code.push(CilOp::ConvI4); code.push(CilOp::LdelemI8);
                if let Some(d) = dst {
                    if w(*d) == W::I32 { code.push(CilOp::ConvI4); }
                    code.push(CilOp::Stloc(lname(*d)));
                } else { code.push(CilOp::Pop); }
            }
            Callee::Runtime(Rt::MsgSend) | Callee::Runtime(Rt::MsgSendTo) => {
                // mbox[0]=1; mbox[1]=val; mbox[2]=tag
                code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::mbox")));
                code.push(CilOp::LdcI8(0)); code.push(CilOp::ConvI4); code.push(CilOp::LdcI8(1)); code.push(CilOp::StelemI8);
                code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::mbox")));
                code.push(CilOp::LdcI8(1)); code.push(CilOp::ConvI4);
                code.push(CilOp::Ldloc(lname(args[1])));
                if w(args[1]) == W::I32 { code.push(CilOp::ConvI8); }
                code.push(CilOp::StelemI8);
                code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::mbox")));
                code.push(CilOp::LdcI8(2)); code.push(CilOp::ConvI4);
                code.push(CilOp::Ldloc(lname(args[0])));
                if w(args[0]) == W::I32 { code.push(CilOp::ConvI8); }
                code.push(CilOp::StelemI8);
                if let Some(d) = dst { if w(*d) == W::I32 { code.push(CilOp::ConvI4); } code.push(CilOp::Stloc(lname(*d))); }
            }
            Callee::Runtime(Rt::MsgRecv) => {
                let zn = fresh(); let done = format!("{}_d", zn);
                code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::mbox")));
                code.push(CilOp::LdcI8(0)); code.push(CilOp::ConvI4); code.push(CilOp::LdelemI8);
                code.push(CilOp::LdcI8(0)); code.push(CilOp::Ceq); code.push(CilOp::Brtrue(zn.clone()));
                code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::mbox")));
                code.push(CilOp::LdcI8(1)); code.push(CilOp::ConvI4); code.push(CilOp::LdelemI8);
                code.push(CilOp::Stloc(String::from("TMPH")));
                code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::mbox")));
                code.push(CilOp::LdcI8(0)); code.push(CilOp::ConvI4); code.push(CilOp::LdcI8(0)); code.push(CilOp::StelemI8);
                code.push(CilOp::Br(done.clone()));
                code.push(CilOp::Label(zn.clone()));
                code.push(CilOp::LdcI8(0)); code.push(CilOp::Stloc(String::from("TMPH")));
                code.push(CilOp::Label(done.clone()));
                code.push(CilOp::Ldloc(String::from("TMPH")));
                if let Some(d) = dst {
                    if w(*d) == W::I32 { code.push(CilOp::ConvI4); }
                    code.push(CilOp::Stloc(lname(*d)));
                } else { code.push(CilOp::Pop); }
            }
            Callee::Runtime(Rt::MsgRecvTag) => {
                let no = fresh(); let done = format!("{}_d", no);
                code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::mbox")));
                code.push(CilOp::LdcI8(0)); code.push(CilOp::ConvI4); code.push(CilOp::LdelemI8);
                code.push(CilOp::LdcI8(0)); code.push(CilOp::Ceq); code.push(CilOp::Brtrue(no.clone()));
                code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::mbox")));
                code.push(CilOp::LdcI8(2)); code.push(CilOp::ConvI4); code.push(CilOp::LdelemI8);
                code.push(CilOp::Ldloc(lname(args[0])));
                if w(args[0]) == W::I32 { code.push(CilOp::ConvI8); }
                code.push(CilOp::Ceq); code.push(CilOp::LdcI8(0)); code.push(CilOp::Ceq);
                code.push(CilOp::Brfalse(no.clone()));
                code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::mbox")));
                code.push(CilOp::LdcI8(1)); code.push(CilOp::ConvI4); code.push(CilOp::LdelemI8);
                code.push(CilOp::Stloc(String::from("TMPH")));
                code.push(CilOp::Ldsfld(String::from("int64[] EasyProgram::mbox")));
                code.push(CilOp::LdcI8(0)); code.push(CilOp::ConvI4); code.push(CilOp::LdcI8(0)); code.push(CilOp::StelemI8);
                code.push(CilOp::Br(done.clone()));
                code.push(CilOp::Label(no.clone()));
                code.push(CilOp::LdcI8(0)); code.push(CilOp::Stloc(String::from("TMPH")));
                code.push(CilOp::Label(done.clone()));
                code.push(CilOp::Ldloc(String::from("TMPH")));
                if let Some(d) = dst {
                    if w(*d) == W::I32 { code.push(CilOp::ConvI4); }
                    code.push(CilOp::Stloc(lname(*d)));
                } else { code.push(CilOp::Pop); }
            }
            Callee::Foreign(name) if name == easy_lang_mir::rtlib::SYM_LIST_SUM => {
                push_handle(code, args[0], lname, w);
                code.push(CilOp::Call(String::from("int64 EasyProgram::__linq_sum(int64)")));
                if let Some(d) = dst { store_handle(code, *d, lname, w); } else { code.push(CilOp::Pop); }
            }
            Callee::Foreign(name) if name.starts_with("ext/clr/") => {
                if let Some((form, owner, meth, fargs, fret)) = parse_clr_symbol(name) {
                    if matches!(form.as_str(), "box" | "unbox" | "box-str" | "box-int" | "unbox-str" | "list-from-obj") {
                        return lower_clr_ext_adapter(&form, name, code, dst, args, lname, w);
                    }
                    return lower_clr_ext(&form, &owner, &meth, &fargs, &fret, code, dst, args, lname, w, fresh);
                }
                let (ty, meth, fargs, fret) = parse_clr_foreign(name)?;
                if fargs.len() != args.len() {
                    return Err(format!("mir-clr: ext/clr `{}` expects {} args, got {}", name, fargs.len(), args.len()));
                }
                for (k, &a) in args.iter().enumerate() {
                    code.push(CilOp::Ldloc(lname(a)));
                    let want = fargs[k].as_str();
                    let have = match w(a) { W::I32 => "int32", W::I64 => "int64", W::F => "float64" };
                    if have != want {
                        let wi = want == "int32" || want == "int64";
                        if wi && have == "float64" { code.push(CilOp::ConvI8FromR8); }
                        if want == "int64" && have == "int32" { code.push(CilOp::ConvI8); }
                        if want == "int32" && have == "int64" { code.push(CilOp::ConvI4); }
                        if want == "float64" && have == "int32" { code.push(CilOp::ConvI8); code.push(CilOp::ConvR8); }
                        if want == "float64" && have == "int64" { code.push(CilOp::ConvR8); }
                    }
                }
                code.push(CilOp::Call(format!("{} {}::{}({})", fret, ty, meth, fargs.join(", "))));
                if let Some(d) = dst {
                    match fret.as_str() {
                        "void" => { code.push(CilOp::LdcI8(0)); if w(*d) == W::I32 { code.push(CilOp::ConvI4); } code.push(CilOp::Stloc(lname(*d))); }
                        "int32" => {
                            if w(*d) == W::I32 { code.push(CilOp::Stloc(lname(*d))); }
                            else if w(*d) == W::I64 { code.push(CilOp::ConvI8); code.push(CilOp::Stloc(lname(*d))); }
                            else { code.push(CilOp::ConvI8); code.push(CilOp::ConvR8); code.push(CilOp::Stloc(lname(*d))); }
                        }
                        "int64" => {
                            if w(*d) == W::I64 { code.push(CilOp::Stloc(lname(*d))); }
                            else if w(*d) == W::I32 { code.push(CilOp::ConvI4); code.push(CilOp::Stloc(lname(*d))); }
                            else { code.push(CilOp::ConvR8); code.push(CilOp::Stloc(lname(*d))); }
                        }
                        "float64" => {
                            if w(*d) == W::F { code.push(CilOp::Stloc(lname(*d))); }
                            else if w(*d) == W::I64 { code.push(CilOp::ConvI8FromR8); code.push(CilOp::Stloc(lname(*d))); }
                            else { code.push(CilOp::ConvI8FromR8); code.push(CilOp::ConvI4); code.push(CilOp::Stloc(lname(*d))); }
                        }
                        _ => code.push(CilOp::Pop),
                    }
                } else if fret != "void" {
                    code.push(CilOp::Pop);
                }
            }
            Callee::Runtime(Rt::Syscall) | Callee::Runtime(Rt::Atomic) => {
                code.push(CilOp::LdcI8(0));
                if let Some(d) = dst {
                    if w(*d) == W::I32 { code.push(CilOp::Stloc(lname(*d))); } else { code.push(CilOp::Stloc(lname(*d))); }
                } else { code.push(CilOp::Pop); }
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

fn clr_reserved_word(name: &str) -> bool {
    matches!(name,
        "add" | "sub" | "mul" | "div" | "rem" | "and" | "or" | "xor" | "not" | "neg" | "shl" | "shr"
        | "ceq" | "cgt" | "clt" | "call" | "callvirt" | "newobj" | "ldarg" | "ldloc" | "stloc"
        | "ldfld" | "stfld" | "ldsfld" | "stsfld" | "ldstr" | "ret" | "pop" | "dup" | "box"
        | "unbox" | "castclass" | "isinst" | "conv" | "nop" | "br" | "brtrue" | "brfalse"
        | "newarr" | "ldlen" | "ldelem" | "stelem" | "field" | "method" | "class" | "string"
        | "int32" | "int64" | "float64" | "void" | "bool" | "object" | "public" | "private"
        | "static" | "assembly" | "module" | "namespace" | "value" | "type" | "default" | "this"
        | "base" | "true" | "false" | "null" | "else" | "end" | "finally" | "try" | "catch"
        | "switch" | "return" | "if" | "for" | "while" | "do" | "goto" | "leave" | "throw"
        | "new" | "sizeof" | "initobj" | "readonly" | "volatile" | "constrained" | "unaligned"
        | "tail" | "cpobj" | "cpblk" | "initblk" | "localloc" | "endfilter" | "endfinally"
    )
}

/// Hosted-object marshalling helpers for `ext/clr/...` calls (real .NET objects behind handles).
fn clr_ext_helpers() -> Vec<ClrMethod> {
    use CilOp::*;
    let mut v = Vec::new();
    // __obj_new(object) -> int64 : idx = objtabN++; objtab[idx] = o; return TAG | idx
    {
        let code = alloc::vec![
            Ldsfld(String::from("int64 EasyProgram::objtabN")), Stloc(String::from("idx")),
            Ldsfld(String::from("object[] EasyProgram::objtab")),
            Ldloc(String::from("idx")), ConvI4,
            Ldarg(0),
            StelemRef,
            Ldloc(String::from("idx")), LdcI8(1), Add,
            Stsfld(String::from("int64 EasyProgram::objtabN")),
            Ldloc(String::from("idx")), LdcI8(HOST_OBJ_TAG), Or, Ret,
        ];
        v.push(ClrMethod { name: String::from("__obj_new"), is_static: true,
            params: alloc::vec![String::from("object")], ret: String::from("int64"),
            max_stack: 8, locals: alloc::vec![(String::from("idx"), String::from("int64"))], code, entry: false });
    }
    // __box_int(int64) -> int64 : box Int64 -> object handle
    {
        let code = alloc::vec![
            Ldarg(0), Box(String::from("[mscorlib]System.Int64")),
            Call(String::from("int64 EasyProgram::__obj_new(object)")), Ret,
        ];
        v.push(ClrMethod { name: String::from("__box_int"), is_static: true,
            params: alloc::vec![String::from("int64")], ret: String::from("int64"),
            max_stack: 4, locals: Vec::new(), code, entry: false });
    }
    // __box_str(int64) -> int64 : strtab[h] -> object handle
    {
        let code = alloc::vec![
            Ldsfld(String::from("string[] EasyProgram::strtab")), Ldarg(0), ConvI4, LdelemRef,
            Call(String::from("int64 EasyProgram::__obj_new(object)")), Ret,
        ];
        v.push(ClrMethod { name: String::from("__box_str"), is_static: true,
            params: alloc::vec![String::from("int64")], ret: String::from("int64"),
            max_stack: 4, locals: Vec::new(), code, entry: false });
    }
    // __objstr_new(int64) -> int64 : objtab handle holding string -> string-table handle
    {
        let code = alloc::vec![
            Ldsfld(String::from("object[] EasyProgram::objtab")),
            Ldarg(0), LdcI8(HOST_OBJ_TAG), Xor, ConvI4, LdelemRef,
            Castclass(String::from("string")),
            Call(String::from("int64 EasyProgram::__hoststr_new(string)")), Ret,
        ];
        v.push(ClrMethod { name: String::from("__objstr_new"), is_static: true,
            params: alloc::vec![String::from("int64")], ret: String::from("int64"),
            max_stack: 6, locals: Vec::new(), code, entry: false });
    }
    // __unbox(int64) -> int64 : objtab handle -> Number/String/unboxed value
    {
        let code = alloc::vec![
            // tagged handle?
            Ldarg(0), LdcI8(HOST_OBJ_TAG), And, LdcI8(HOST_OBJ_TAG), Ceq,
            Brtrue(String::from("ub_obj")),
            Br(String::from("ub_plain")),
            Label(String::from("ub_obj")),
            Ldsfld(String::from("object[] EasyProgram::objtab")),
            Ldarg(0), LdcI8(HOST_OBJ_TAG), Xor, ConvI4, LdelemRef,
            Stloc(String::from("o")),
            // Int64?
            Ldloc(String::from("o")), Isinst(String::from("[mscorlib]System.Int64")),
            Brfalse(String::from("ub_chkstr")),
            Ldloc(String::from("o")), UnboxAny(String::from("int64")), Ret,
            Label(String::from("ub_chkstr")),
            Ldloc(String::from("o")), Isinst(String::from("string")),
            Brfalse(String::from("ub_zero")),
            Ldloc(String::from("o")), Castclass(String::from("string")),
            Call(String::from("int64 EasyProgram::__hoststr_new(string)")), Ret,
            Label(String::from("ub_zero")),
            LdcI8(0), Ret,
            Label(String::from("ub_plain")),
            Ldarg(0), Ret,
        ];
        v.push(ClrMethod { name: String::from("__unbox"), is_static: true,
            params: alloc::vec![String::from("int64")], ret: String::from("int64"),
            max_stack: 8, locals: alloc::vec![(String::from("o"), String::from("object"))], code, entry: false });
    }
    // __list_from_obj(int64) -> int64 : a .NET IEnumerable (Dictionary keys/values) -> internal list
    {
        let code = alloc::vec![
            // col = (IEnumerable) objtab[h & ~TAG]
            Ldsfld(String::from("object[] EasyProgram::objtab")),
            Ldarg(0), LdcI8(HOST_OBJ_TAG), Xor, ConvI4, LdelemRef,
            Castclass(String::from("[mscorlib]System.Collections.IEnumerable")),
            Stloc(String::from("col")),
            Newobj(String::from("[mscorlib]System.Collections.ArrayList::.ctor()")),
            Stloc(String::from("lst")),
            Ldloc(String::from("col")), Callvirt(String::from("class [mscorlib]System.Collections.IEnumerator [mscorlib]System.Collections.IEnumerable::GetEnumerator()")),
            Stloc(String::from("en")),
            Label(String::from("lfo_lp")),
            Ldloc(String::from("en")), Callvirt(String::from("bool [mscorlib]System.Collections.IEnumerator::MoveNext()")),
            Brfalse(String::from("lfo_done")),
            Ldloc(String::from("lst")),
            Ldloc(String::from("en")), Callvirt(String::from("object [mscorlib]System.Collections.IEnumerator::get_Current()")),
            Callvirt(String::from("int32 [mscorlib]System.Collections.ArrayList::Add(object)")),
            Pop,
            Br(String::from("lfo_lp")),
            Label(String::from("lfo_done")),
            // int64[] arr = new int64[count]
            Ldloc(String::from("lst")), Callvirt(String::from("int32 [mscorlib]System.Collections.ArrayList::get_Count()")),
            NewarrI8, Stloc(String::from("arr")),
            LdcI4(0), Stloc(String::from("i")),
            Label(String::from("lfo_lp2")),
            Ldloc(String::from("i")), Ldloc(String::from("arr")), Ldlen, ConvI4, BneUn(String::from("lfo_body2")),
            Br(String::from("lfo_done2")),
            Label(String::from("lfo_body2")),
            Ldloc(String::from("arr")), Ldloc(String::from("i")),
            Ldloc(String::from("lst")), Ldloc(String::from("i")),
            Callvirt(String::from("object [mscorlib]System.Collections.ArrayList::get_Item(int32)")),
            Call(String::from("int64 EasyProgram::__obj_new(object)")),
            Call(String::from("int64 EasyProgram::__unbox(int64)")),
            StelemI8,
            Ldloc(String::from("i")), LdcI4(1), Add, Stloc(String::from("i")),
            Br(String::from("lfo_lp2")),
            Label(String::from("lfo_done2")),
            Ldloc(String::from("arr")),
            Call(String::from("int64 EasyProgram::__hostlist_new(int64[])")),
            Ret,
        ];
        v.push(ClrMethod { name: String::from("__list_from_obj"), is_static: true,
            params: alloc::vec![String::from("int64")], ret: String::from("int64"),
            max_stack: 12,
            locals: alloc::vec![
                (String::from("col"), String::from("class [mscorlib]System.Collections.IEnumerable")),
                (String::from("lst"), String::from("class [mscorlib]System.Collections.ArrayList")),
                (String::from("en"), String::from("class [mscorlib]System.Collections.IEnumerator")),
                (String::from("arr"), String::from("int64[]")),
                (String::from("i"), String::from("int32")),
            ], code, entry: false });
    }
    v
}

fn clr_printbool_helper() -> ClrMethod {
    use CilOp::*;
    let code = alloc::vec![
        Ldarg(0),
        LdcI8(0),
        Ceq,
        Brtrue(String::from("f")),
        Ldstr(String::from("true")),
        Call(String::from("void [mscorlib]System.Console::WriteLine(string)")),
        Br(String::from("d")),
        Label(String::from("f")),
        Ldstr(String::from("false")),
        Call(String::from("void [mscorlib]System.Console::WriteLine(string)")),
        Label(String::from("d")),
        LdcI8(0),
        Ret,
    ];
    ClrMethod {
        name: String::from("__printbool"), is_static: true,
        params: alloc::vec![String::from("int64")],
        ret: String::from("int64"), max_stack: 8,
        locals: Vec::new(), code, entry: false,
    }
}
fn str_helper_cat() -> ClrMethod {
    use CilOp::*;
    let code = alloc::vec![
        Ldsfld(String::from("int64 EasyProgram::strtabN")),
        Call(String::from("int64 EasyProgram::__growstr(int64)")),
        Stloc(String::from("h")),
        Ldloc(String::from("h")), LdcI8(1), Add,
        Stsfld(String::from("int64 EasyProgram::strtabN")),
        Ldsfld(String::from("string[] EasyProgram::strtab")),
        Ldloc(String::from("h")), ConvI4,
        Ldsfld(String::from("string[] EasyProgram::strtab")),
        Ldarg(0), ConvI4, LdelemRef,
        Ldsfld(String::from("string[] EasyProgram::strtab")),
        Ldarg(1), ConvI4, LdelemRef,
        Call(String::from("string [mscorlib]System.String::Concat(string, string)")),
        StelemRef,
        Ldloc(String::from("h")), Ret,
    ];
    ClrMethod {
        name: String::from("__strcat"), is_static: true,
        params: alloc::vec![String::from("int64"), String::from("int64")],
        ret: String::from("int64"), max_stack: 8,
        locals: alloc::vec![(String::from("h"), String::from("int64"))],
        code, entry: false,
    }
}
fn str_helper_slice() -> ClrMethod {
    use CilOp::*;
    let code = alloc::vec![
        Ldsfld(String::from("int64 EasyProgram::strtabN")),
        Call(String::from("int64 EasyProgram::__growstr(int64)")),
        Stloc(String::from("h")),
        Ldloc(String::from("h")), LdcI8(1), Add,
        Stsfld(String::from("int64 EasyProgram::strtabN")),
        Ldsfld(String::from("string[] EasyProgram::strtab")),
        Ldloc(String::from("h")), ConvI4,
        Ldsfld(String::from("string[] EasyProgram::strtab")),
        Ldarg(0), ConvI4, LdelemRef,
        Ldarg(1), ConvI4,
        Ldarg(2), ConvI4,
        Callvirt(String::from("string [mscorlib]System.String::Substring(int32, int32)")),
        StelemRef,
        Ldloc(String::from("h")), Ret,
    ];
    ClrMethod {
        name: String::from("__strslice"), is_static: true,
        params: alloc::vec![String::from("int64"), String::from("int64"), String::from("int64")],
        ret: String::from("int64"), max_stack: 8,
        locals: alloc::vec![(String::from("h"), String::from("int64"))],
        code, entry: false,
    }
}
fn str_helper_eq() -> ClrMethod {
    use CilOp::*;
    let code = alloc::vec![
        Ldsfld(String::from("string[] EasyProgram::strtab")),
        Ldarg(0), ConvI4, LdelemRef,
        Ldsfld(String::from("string[] EasyProgram::strtab")),
        Ldarg(1), ConvI4, LdelemRef,
        Call(String::from("bool [mscorlib]System.String::op_Equality(string, string)")),
        Brtrue(String::from("eq")),
        LdcI8(0), Ret,
        Label(String::from("eq")),
        LdcI8(1), Ret,
    ];
    ClrMethod {
        name: String::from("__streq"), is_static: true,
        params: alloc::vec![String::from("int64"), String::from("int64")],
        ret: String::from("int64"), max_stack: 6,
        locals: alloc::vec![], code, entry: false,
    }
}
fn str_helper_int2str() -> ClrMethod {
    use CilOp::*;
    let code = alloc::vec![
        Ldsfld(String::from("int64 EasyProgram::strtabN")),
        Call(String::from("int64 EasyProgram::__growstr(int64)")),
        Stloc(String::from("h")),
        Ldloc(String::from("h")), LdcI8(1), Add,
        Stsfld(String::from("int64 EasyProgram::strtabN")),
        Ldsfld(String::from("string[] EasyProgram::strtab")),
        Ldloc(String::from("h")), ConvI4,
        Ldarg(0),
        Call(String::from("string [mscorlib]System.Convert::ToString(int64)")),
        StelemRef,
        Ldloc(String::from("h")), Ret,
    ];
    ClrMethod {
        name: String::from("__int2str"), is_static: true,
        params: alloc::vec![String::from("int64")],
        ret: String::from("int64"), max_stack: 6,
        locals: alloc::vec![(String::from("h"), String::from("int64"))],
        code, entry: false,
    }
}
fn str_helper_hoststr() -> ClrMethod {
    use CilOp::*;
    let code = alloc::vec![
        Ldsfld(String::from("string[] EasyProgram::strtab")),
        Ldarg(0), ConvI4, LdelemRef,
        Ret,
    ];
    ClrMethod {
        name: String::from("__hoststr"), is_static: true,
        params: alloc::vec![String::from("int64")],
        ret: String::from("string"), max_stack: 4,
        locals: Vec::new(), code, entry: false,
    }
}
fn str_helper_hoststr_new() -> ClrMethod {
    use CilOp::*;
    let code = alloc::vec![
        Ldsfld(String::from("int64 EasyProgram::strtabN")),
        Call(String::from("int64 EasyProgram::__growstr(int64)")),
        Stloc(String::from("h")),
        Ldloc(String::from("h")), LdcI8(1), Add,
        Stsfld(String::from("int64 EasyProgram::strtabN")),
        Ldsfld(String::from("string[] EasyProgram::strtab")),
        Ldloc(String::from("h")), ConvI4,
        Ldarg(0),
        StelemRef,
        Ldloc(String::from("h")), Ret,
    ];
    ClrMethod {
        name: String::from("__hoststr_new"), is_static: true,
        params: alloc::vec![String::from("string")],
        ret: String::from("int64"), max_stack: 6,
        locals: alloc::vec![(String::from("h"), String::from("int64"))],
        code, entry: false,
    }
}
fn record_helper_hostrec(nf: i64) -> ClrMethod {
    use CilOp::*;
    // __hostrec(int64 obj) -> int64[]: object block [refcount @0][reserved @8][f0 @16]...
    let code = alloc::vec![
        LdcI8(nf), ConvI4, NewarrI8, Stloc(String::from("dstarr")),
        LdcI4(0), Stloc(String::from("ix")),
        Label(String::from("hr_lp")),
        Ldloc(String::from("ix")), LdcI8(nf), ConvI4, BneUn(String::from("hr_body")),
        Br(String::from("hr_done")),
        Label(String::from("hr_body")),
        Ldloc(String::from("dstarr")), Ldloc(String::from("ix")),
        Ldsfld(String::from("int64[] EasyProgram::arena8")),
        Ldarg(0), LdcI8(16), Add, LdcI4(3), Shr, ConvI4,
        Ldloc(String::from("ix")), Add,
        LdelemI8,
        StelemI8,
        Ldloc(String::from("ix")), LdcI4(1), Add, Stloc(String::from("ix")),
        Br(String::from("hr_lp")),
        Label(String::from("hr_done")),
        Ldloc(String::from("dstarr")), Ret,
    ];
    ClrMethod {
        name: String::from("__hostrec"), is_static: true,
        params: alloc::vec![String::from("int64")],
        ret: String::from("int64[]"), max_stack: 10,
        locals: alloc::vec![(String::from("dstarr"), String::from("int64[]")), (String::from("ix"), String::from("int32"))],
        code, entry: false,
    }
}
fn record_helper_hostrec_new(nf: i64) -> ClrMethod {
    use CilOp::*;
    // __hostrec_new(int64[] fields) -> int64: allocate (2 + nf) words; refcount 1 at [0];
    // fields at byte offset 16 + 8*i.
    let words = 2 + nf;
    let code = alloc::vec![
        Ldsfld(String::from("int64 EasyProgram::arenaTop")), LdcI8(7), Add, LdcI8(-8), And, Stloc(String::from("topp")),
        Ldloc(String::from("topp")), LdcI8(words * 8), Add, Stsfld(String::from("int64 EasyProgram::arenaTop")),
        Ldsfld(String::from("int64[] EasyProgram::arena8")),
        Ldloc(String::from("topp")), LdcI4(3), Shr, ConvI4,
        LdcI8(1), StelemI8,
        LdcI4(0), Stloc(String::from("ix")),
        Label(String::from("hn_lp")),
        Ldloc(String::from("ix")), LdcI8(nf), ConvI4, BneUn(String::from("hn_body")),
        Br(String::from("hn_done")),
        Label(String::from("hn_body")),
        Ldsfld(String::from("int64[] EasyProgram::arena8")),
        Ldloc(String::from("topp")), LdcI8(16), Add, LdcI4(3), Shr, ConvI4,
        Ldloc(String::from("ix")), Add,
        Ldarg(0), Ldloc(String::from("ix")), LdelemI8,
        StelemI8,
        Ldloc(String::from("ix")), LdcI4(1), Add, Stloc(String::from("ix")),
        Br(String::from("hn_lp")),
        Label(String::from("hn_done")),
        Ldloc(String::from("topp")), Ret,
    ];
    ClrMethod {
        name: String::from("__hostrec_new"), is_static: true,
        params: alloc::vec![String::from("int64[]")],
        ret: String::from("int64"), max_stack: 12,
        locals: alloc::vec![(String::from("topp"), String::from("int64")), (String::from("ix"), String::from("int32"))],
        code, entry: false,
    }
}
fn list_helper_hostlist() -> ClrMethod {
    use CilOp::*;
    // __hostlist(int64 list) -> int64[]: list block [len][cap][data]; data are 8-byte words in arena8.
    let code = alloc::vec![
        Ldsfld(String::from("int64[] EasyProgram::arena8")),
        Ldarg(0), LdcI4(3), Shr, ConvI4, LdelemI8,
        ConvI4, Stloc(String::from("nn")),
        Ldloc(String::from("nn")), NewarrI8, Stloc(String::from("dstarr")),
        Ldsfld(String::from("int64[] EasyProgram::arena8")),
        Ldarg(0), LdcI4(3), Shr, ConvI4, LdcI8(2), ConvI4, Add,
        LdelemI8, Stloc(String::from("dptr")),
        LdcI4(0), Stloc(String::from("ix")),
        Label(String::from("hl_lp")),
        Ldloc(String::from("ix")), Ldloc(String::from("nn")), BneUn(String::from("hl_body")),
        Br(String::from("hl_done")),
        Label(String::from("hl_body")),
        Ldloc(String::from("dstarr")), Ldloc(String::from("ix")),
        Ldsfld(String::from("int64[] EasyProgram::arena8")),
        Ldloc(String::from("dptr")), LdcI4(3), Shr, ConvI4, Ldloc(String::from("ix")), Add,
        LdelemI8,
        StelemI8,
        Ldloc(String::from("ix")), LdcI4(1), Add, Stloc(String::from("ix")),
        Br(String::from("hl_lp")),
        Label(String::from("hl_done")),
        Ldloc(String::from("dstarr")), Ret,
    ];
    ClrMethod {
        name: String::from("__hostlist"), is_static: true,
        params: alloc::vec![String::from("int64")],
        ret: String::from("int64[]"), max_stack: 10,
        locals: alloc::vec![(String::from("nn"), String::from("int32")), (String::from("dstarr"), String::from("int64[]")), (String::from("dptr"), String::from("int64")), (String::from("ix"), String::from("int32"))],
        code, entry: false,
    }
}
fn list_helper_hostlist_new() -> ClrMethod {
    use CilOp::*;
    // __hostlist_new(int64[] arr) -> int64: allocate [len][cap][data] block + data words in arena8.
    let code = alloc::vec![
        Ldarg(0), Ldlen, ConvI4, Stloc(String::from("nn")),
        Ldsfld(String::from("int64 EasyProgram::arenaTop")), LdcI8(7), Add, LdcI8(-8), And, Stloc(String::from("topp")),
        Ldloc(String::from("topp")), LdcI8(24), Add, Stsfld(String::from("int64 EasyProgram::arenaTop")),
        Ldloc(String::from("topp")), LdcI8(24), Add, LdcI8(7), Add, LdcI8(-8), And, Stloc(String::from("dptr")),
        Ldloc(String::from("dptr")), Ldloc(String::from("nn")), ConvI8, LdcI8(8), Mul, Add,
        Stsfld(String::from("int64 EasyProgram::arenaTop")),
        Ldsfld(String::from("int64[] EasyProgram::arena8")),
        Ldloc(String::from("topp")), LdcI4(3), Shr, ConvI4,
        Ldloc(String::from("nn")), ConvI8, StelemI8,
        Ldsfld(String::from("int64[] EasyProgram::arena8")),
        Ldloc(String::from("topp")), LdcI8(8), Add, LdcI4(3), Shr, ConvI4,
        Ldloc(String::from("nn")), ConvI8, StelemI8,
        Ldsfld(String::from("int64[] EasyProgram::arena8")),
        Ldloc(String::from("topp")), LdcI8(16), Add, LdcI4(3), Shr, ConvI4,
        Ldloc(String::from("dptr")), StelemI8,
        LdcI4(0), Stloc(String::from("ix")),
        Label(String::from("hln_lp")),
        Ldloc(String::from("ix")), Ldloc(String::from("nn")), BneUn(String::from("hln_body")),
        Br(String::from("hln_done")),
        Label(String::from("hln_body")),
        Ldsfld(String::from("int64[] EasyProgram::arena8")),
        Ldloc(String::from("dptr")), LdcI4(3), Shr, ConvI4, Ldloc(String::from("ix")), Add,
        Ldarg(0), Ldloc(String::from("ix")), LdelemI8,
        StelemI8,
        Ldloc(String::from("ix")), LdcI4(1), Add, Stloc(String::from("ix")),
        Br(String::from("hln_lp")),
        Label(String::from("hln_done")),
        Ldloc(String::from("topp")), Ret,
    ];
    ClrMethod {
        name: String::from("__hostlist_new"), is_static: true,
        params: alloc::vec![String::from("int64[]")],
        ret: String::from("int64"), max_stack: 12,
        locals: alloc::vec![(String::from("nn"), String::from("int32")), (String::from("topp"), String::from("int64")), (String::from("dptr"), String::from("int64")), (String::from("ix"), String::from("int32"))],
        code, entry: false,
    }
}
fn str_helper_strjoin() -> ClrMethod {
    use CilOp::*;
    // __strjoin(int64 sep, int64 list) -> int64: join elements of internal list block
    // [len][cap][data] in arena8, converting integer elements with Convert::ToString.
    let code = alloc::vec![
        // locals: sb (StringBuilder), n (int32), i (int32), data (int64), v (int64)
        Newobj(String::from("[mscorlib]System.Text.StringBuilder::.ctor()")),
        Stloc(String::from("sb")),
        Ldsfld(String::from("int64[] EasyProgram::arena8")),
        Ldarg(1), LdcI4(3), Shr, ConvI4, LdelemI8, ConvI4,
        Stloc(String::from("n")),
        Ldsfld(String::from("int64[] EasyProgram::arena8")),
        Ldarg(1), LdcI8(16), Add, LdcI4(3), Shr, ConvI4, LdelemI8,
        Stloc(String::from("data")),
        LdcI4(0), Stloc(String::from("i")),
        Label(String::from("sj_lp")),
        Ldloc(String::from("i")), Ldloc(String::from("n")),
        BneUn(String::from("sj_body")),
        Br(String::from("sj_done")),
        Label(String::from("sj_body")),
        Ldloc(String::from("i")), LdcI4(0), Ceq,
        Brtrue(String::from("sj_nosep")),
        Ldloc(String::from("sb")),
        Ldsfld(String::from("string[] EasyProgram::strtab")),
        Ldarg(0), ConvI4, LdelemRef,
        Callvirt(String::from("class [mscorlib]System.Text.StringBuilder [mscorlib]System.Text.StringBuilder::Append(string)")),
        Pop,
        Label(String::from("sj_nosep")),
        Ldsfld(String::from("int64[] EasyProgram::arena8")),
        Ldloc(String::from("data")), LdcI4(3), Shr, ConvI4, Ldloc(String::from("i")), Add, LdelemI8,
        Stloc(String::from("v")),
        Ldloc(String::from("v")),
        Call(String::from("int64 EasyProgram::__isstr(int64)")),
        LdcI8(0), Ceq,
        Brtrue(String::from("sj_num")),
        Ldloc(String::from("sb")),
        Ldsfld(String::from("string[] EasyProgram::strtab")),
        Ldloc(String::from("v")), ConvI4, LdelemRef,
        Callvirt(String::from("class [mscorlib]System.Text.StringBuilder [mscorlib]System.Text.StringBuilder::Append(string)")),
        Pop,
        Br(String::from("sj_next")),
        Label(String::from("sj_num")),
        Ldloc(String::from("sb")),
        Ldloc(String::from("v")),
        Call(String::from("string [mscorlib]System.Convert::ToString(int64)")),
        Callvirt(String::from("class [mscorlib]System.Text.StringBuilder [mscorlib]System.Text.StringBuilder::Append(string)")),
        Pop,
        Label(String::from("sj_next")),
        Ldloc(String::from("i")), LdcI4(1), Add, Stloc(String::from("i")),
        Br(String::from("sj_lp")),
        Label(String::from("sj_done")),
        Ldloc(String::from("sb")),
        Callvirt(String::from("string [mscorlib]System.Text.StringBuilder::ToString()")),
        Call(String::from("int64 EasyProgram::__hoststr_new(string)")),
        Ret,
    ];
    ClrMethod {
        name: String::from("__strjoin"), is_static: true,
        params: alloc::vec![String::from("int64"), String::from("int64")],
        ret: String::from("int64"), max_stack: 12,
        locals: alloc::vec![
            (String::from("sb"), String::from("class [mscorlib]System.Text.StringBuilder")),
            (String::from("n"), String::from("int32")), (String::from("i"), String::from("int32")),
            (String::from("data"), String::from("int64")), (String::from("v"), String::from("int64")),
        ],
        code, entry: false,
    }
}
fn str_helper_isstr() -> ClrMethod {
    use CilOp::*;
    // __isstr(int64 h) -> int64: 1 iff h is a valid strtab slot (0 <= h < len && strtab[h] != null).
    let code = alloc::vec![
        Ldarg(0), LdcI8(0), Clt,
        Brtrue(String::from("is_no")),
        Ldarg(0), LdcI8(1024), Clt,
        Brtrue(String::from("is_chk")),
        Br(String::from("is_no")),
        Label(String::from("is_chk")),
        Ldsfld(String::from("string[] EasyProgram::strtab")),
        Ldarg(0), ConvI4, LdelemRef,
        Brfalse(String::from("is_no")),
        LdcI8(1), Ret,
        Label(String::from("is_no")),
        LdcI8(0), Ret,
    ];
    ClrMethod {
        name: String::from("__isstr"), is_static: true,
        params: alloc::vec![String::from("int64")],
        ret: String::from("int64"), max_stack: 6,
        locals: alloc::vec![], code, entry: false,
    }
}
fn str_helper_grow() -> ClrMethod {
    use CilOp::*;
    // __growstr(int64 need) -> int64: ensure strtab has room for index `need` (doubles if needed).
    let code = alloc::vec![
        Ldsfld(String::from("string[] EasyProgram::strtab")),
        Ldlen,
        ConvI4,
        Stloc(String::from("len")),
        Ldarg(0), ConvI4, Ldloc(String::from("len")),
        Clt,
        Brtrue(String::from("g_ok")),
        Ldloc(String::from("len")), LdcI4(2), Mul,
        Stloc(String::from("nlen")),
        Ldloc(String::from("nlen")), Ldarg(0), ConvI4, Cgt,
        Brtrue(String::from("g_size_ok")),
        Ldarg(0), ConvI4, LdcI4(1), Add, Stloc(String::from("nlen")),
        Label(String::from("g_size_ok")),
        Ldloc(String::from("nlen")), NewarrString, Stloc(String::from("na")),
        Ldsfld(String::from("string[] EasyProgram::strtab")),
        LdcI4(0), Ldloc(String::from("na")), LdcI4(0), Ldloc(String::from("len")),
        Call(String::from("void [mscorlib]System.Array::Copy(class [mscorlib]System.Array,int32,class [mscorlib]System.Array,int32,int32)")),
        Ldloc(String::from("na")), Stsfld(String::from("string[] EasyProgram::strtab")),
        Label(String::from("g_ok")),
        Ldarg(0), Ret,
    ];
    ClrMethod {
        name: String::from("__growstr"), is_static: true,
        params: alloc::vec![String::from("int64")],
        ret: String::from("int64"), max_stack: 8,
        locals: alloc::vec![(String::from("len"), String::from("int32")), (String::from("nlen"), String::from("int32")), (String::from("na"), String::from("string[]"))],
        code, entry: false,
    }
}
fn str_helper_str2int() -> ClrMethod {
    use CilOp::*;
    let code = alloc::vec![
        Ldsfld(String::from("string[] EasyProgram::strtab")),
        Ldarg(0), ConvI4, LdelemRef,
        Call(String::from("int64 [mscorlib]System.Int64::Parse(string)")),
        Ret,
    ];
    ClrMethod {
        name: String::from("__str2int"), is_static: true,
        params: alloc::vec![String::from("int64")],
        ret: String::from("int64"), max_stack: 4,
        locals: alloc::vec![], code, entry: false,
    }
}

// ---------------------------------------------------------------------------------------------
// Hosted CLR (.NET) objects: handle bridge + language-level ext/clr call shapes.
//   handle = HOST_OBJ_TAG | index into static `object[] objtab`; string handles (< 1024) index
//   `strtab`; other integers are boxed on demand (box int64).
// ---------------------------------------------------------------------------------------------

/// Push the CLR reference for a value local `r` on the evaluation stack:
///   tagged object handle -> `objtab[(int)idx]`; string handle (< 1024) -> `strtab[(int)h]`;
///   otherwise box the int64 into `System.Int64`.
fn push_clr_ref(code: &mut Vec<CilOp>, r: VReg, lname: &dyn Fn(VReg) -> String, w: &dyn Fn(VReg) -> W, fresh: &mut dyn FnMut() -> String) {
    use CilOp::*;
    let l_obj = fresh();
    let l_str = fresh();
    let l_notstr = fresh();
    let l_end = fresh();
    code.push(Ldloc(lname(r)));
    if w(r) == W::I32 { code.push(ConvI8); }
    code.push(Stloc(String::from("EXTV")));
    // (v & TAG) == TAG ?
    code.push(Ldloc(String::from("EXTV"))); code.push(LdcI8(HOST_OBJ_TAG)); code.push(And);
    code.push(LdcI8(HOST_OBJ_TAG)); code.push(Ceq);
    code.push(Brtrue(l_obj.clone()));
    // non-negative and < 1024 -> string handle
    code.push(Ldloc(String::from("EXTV"))); code.push(LdcI8(0)); code.push(Clt);
    code.push(Brtrue(l_notstr.clone()));
    code.push(Ldloc(String::from("EXTV"))); code.push(LdcI8(1024)); code.push(Clt);
    code.push(Brtrue(l_str.clone()));
    code.push(Br(l_notstr.clone()));
    code.push(Label(l_str));
    code.push(Ldsfld(String::from("string[] EasyProgram::strtab")));
    code.push(Ldloc(String::from("EXTV"))); code.push(ConvI4); code.push(LdelemRef);
    code.push(Br(l_end.clone()));
    code.push(Label(l_notstr));
    code.push(Ldloc(String::from("EXTV")));
    code.push(Box(String::from("[mscorlib]System.Int64")));
    code.push(Br(l_end.clone()));
    code.push(Label(l_obj));
    code.push(Ldsfld(String::from("object[] EasyProgram::objtab")));
    code.push(Ldloc(String::from("EXTV"))); code.push(LdcI8(HOST_OBJ_TAG)); code.push(Xor);
    code.push(ConvI4); code.push(LdelemRef);
    code.push(Br(l_end.clone()));
    code.push(Label(l_end));
}

/// Push a value argument `r` for a CLR parameter of type `want`.
fn push_clr_arg(code: &mut Vec<CilOp>, r: VReg, want: &str, lname: &dyn Fn(VReg) -> String, w: &dyn Fn(VReg) -> W, fresh: &mut dyn FnMut() -> String) {
    use CilOp::*;
    match want {
        "int64" => {
            code.push(Ldloc(lname(r)));
            if w(r) == W::I32 { code.push(ConvI8); }
        }
        "int32" => {
            code.push(Ldloc(lname(r)));
            if w(r) != W::I32 { code.push(ConvI4); }
        }
        "bool" => {
            code.push(Ldloc(lname(r)));
            if w(r) != W::I32 { code.push(ConvI4); }
            code.push(LdcI4(0)); code.push(Cgt); // bool true if != 0
        }
        "float64" => {
            code.push(Ldloc(lname(r)));
            if w(r) == W::I32 { code.push(ConvI8); }
            if w(r) != W::F { code.push(ConvR8); }
        }
        "string" => {
            code.push(Ldsfld(String::from("string[] EasyProgram::strtab")));
            code.push(Ldloc(lname(r)));
            if w(r) == W::I32 { code.push(ConvI8); }
            code.push(ConvI4); code.push(LdelemRef);
        }
        "!0" | "!1" => {
            push_clr_ref(code, r, lname, w, fresh);
        }
        _ => {
            push_clr_ref(code, r, lname, w, fresh);
            if want != "object" { code.push(Castclass(String::from(want))); }
        }
    }
}

/// Store the top-of-stack CLR value into the MIR destination local `d` according to the CLR
/// return type `ret`.
fn store_clr_ret(code: &mut Vec<CilOp>, d: VReg, ret: &str, lname: &dyn Fn(VReg) -> String, w: &dyn Fn(VReg) -> W) {
    use CilOp::*;
    let dt = w(d);
    match ret {
        "void" => {
            code.push(LdcI8(0));
            store_handle(code, d, lname, w);
        }
        "int32" | "bool" => {
            if dt == W::I32 { code.push(Stloc(lname(d))); }
            else { code.push(ConvI8); code.push(Stloc(lname(d))); }
        }
        "int64" => {
            if dt == W::I32 { code.push(ConvI4); }
            code.push(Stloc(lname(d)));
        }
        "float64" => {
            if dt == W::F { code.push(Stloc(lname(d))); }
            else if dt == W::I32 { code.push(ConvI8FromR8); code.push(ConvI4); code.push(Stloc(lname(d))); }
            else { code.push(ConvI8FromR8); code.push(Stloc(lname(d))); }
        }
        "string" => {
            code.push(Call(String::from("int64 EasyProgram::__hoststr_new(string)")));
            store_handle(code, d, lname, w);
        }
        "!1" | "!0" => {
            code.push(Call(String::from("int64 EasyProgram::__obj_new(object)")));
            store_handle(code, d, lname, w);
        }
        _ => {
            // object / class reference -> object-handle (objtab); null -> 0
            code.push(Call(String::from("int64 EasyProgram::__obj_new(object)")));
            store_handle(code, d, lname, w);
        }
    }
}

/// Value-shape adapters (`ext/clr/box(...)`, `unbox`, `box-str`, `unbox-str`, `list-from-obj`).
fn lower_clr_ext_adapter(form: &str, name: &str, code: &mut Vec<CilOp>, dst: &Option<VReg>, args: &[VReg], lname: &dyn Fn(VReg) -> String, w: &dyn Fn(VReg) -> W) -> Result<(), String> {
    use CilOp::*;
    let Some(&a) = args.first() else { return Err(format!("mir-clr: `{}` needs an argument", name)); };
    code.push(Ldloc(lname(a)));
    if w(a) == W::I32 { code.push(ConvI8); }
    let helper = match form {
        "box" | "box-int" => "__box_int",
        "box-str" => "__box_str",
        "unbox" => "__unbox",
        "unbox-str" => "__objstr_new",
        "list-from-obj" => "__list_from_obj",
        _ => "__unbox",
    };
    code.push(Call(format!("int64 EasyProgram::{}(int64)", helper)));
    if let Some(d) = dst { store_handle(code, *d, lname, w); } else { code.push(Pop); }
    Ok(())
}

/// Lower a language-level `ext/clr` call (`new`, `type-method`, `obj-method`, `iface-method`,
/// `field`) to real CIL against .NET classes.
fn lower_clr_ext(
    form: &str, owner: &str, method: &str, fargs: &[String], fret: &str,
    code: &mut Vec<CilOp>, dst: &Option<VReg>, args: &[VReg],
    lname: &dyn Fn(VReg) -> String, w: &dyn Fn(VReg) -> W, fresh: &mut dyn FnMut() -> String,
) -> Result<(), String> {
    use CilOp::*;
    match form {
        "new" => {
            for (k, &a) in args.iter().enumerate() {
                push_clr_arg(code, a, fargs.get(k).map(|s| s.as_str()).unwrap_or("int64"), lname, w, fresh);
            }
            code.push(Newobj(format!("{}::{}({})", owner, method, fargs.join(", "))));
            // constructed object reference -> object handle
            if let Some(d) = dst { store_clr_ret(code, *d, "object", lname, w); } else { code.push(Pop); }
            return Ok(());
        }
        "type-method" | "static" => {
            for (k, &a) in args.iter().enumerate() {
                push_clr_arg(code, a, fargs.get(k).map(|s| s.as_str()).unwrap_or("int64"), lname, w, fresh);
            }
            code.push(Call(format!("{} {}::{}({})", fret, owner, method, fargs.join(", "))));
        }
        "obj-method" | "iface-method" | "field" => {
            let Some(&recv) = args.first() else { return Err(format!("mir-clr: ext/clr `{}/{}` missing receiver", owner, method)) };
            push_clr_ref(code, recv, lname, w, fresh);
            if owner != "object" { code.push(Castclass(String::from(owner))); }
            for (k, &a) in args.iter().skip(1).enumerate() {
                push_clr_arg(code, a, fargs.get(k).map(|s| s.as_str()).unwrap_or("int64"), lname, w, fresh);
            }
            if form == "field" {
                let ft = if fargs.is_empty() { "int64" } else { fargs[0].as_str() };
                code.push(Ldfld(format!("{} {}::{}", ft, owner, method)));
            } else {
                code.push(Callvirt(format!("{} {}::{}({})", fret, owner, method, fargs.join(", "))));
            }
        }
        _ => return Err(format!("mir-clr: unknown ext/clr form `{}`", form)),
    }
    if let Some(d) = dst { store_clr_ret(code, *d, fret, lname, w); } else if fret != "void" {
        code.push(Pop);
    }
    Ok(())
}

fn push_handle(code: &mut Vec<CilOp>, r: VReg, lname: &dyn Fn(VReg) -> String, w: &dyn Fn(VReg) -> W) {
    code.push(CilOp::Ldloc(lname(r)));
    if w(r) == W::I32 { code.push(CilOp::ConvI8); }
}
fn store_handle(code: &mut Vec<CilOp>, d: VReg, lname: &dyn Fn(VReg) -> String, w: &dyn Fn(VReg) -> W) {
    if w(d) == W::I32 { code.push(CilOp::ConvI4); }
    code.push(CilOp::Stloc(lname(d)));
}

fn clr_mir_task_ctor() -> ClrMethod {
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

/// `void Run()` — worker-thread entry: dispatch on this.t_fidx, load args from this.t_args,
/// call fN, store result in this.t_res.
fn clr_mir_task_run(p: &MProgram) -> ClrMethod {
    let mut code: Vec<CilOp> = Vec::new();
    for (fi, g) in p.funcs.iter().enumerate() {
        let next = format!("mrun_next_{fi}");
        code.push(CilOp::Ldarg(0));
        code.push(CilOp::Ldfld(String::from("int64 EasyProgram::t_fidx")));
        code.push(CilOp::LdcI8(fi as i64));
        code.push(CilOp::BneUn(next.clone()));
        code.push(CilOp::Ldarg(0));
        for (k, t) in g.param_tys.iter().take(6).enumerate() {
            code.push(CilOp::Ldarg(0));
            code.push(CilOp::Ldfld(String::from("int64[] EasyProgram::t_args")));
            code.push(CilOp::LdcI8(k as i64)); code.push(CilOp::ConvI4);
            code.push(CilOp::LdelemI8);
            match w_of(*t) {
                W::I32 => { code.push(CilOp::ConvI4); }
                _ => {}
            }
        }
        let ps: Vec<&str> = g.param_tys.iter().take(6).map(|t| clr_ty(*t)).collect();
        code.push(CilOp::Call(format!(
            "{} {}::f{}({})",
            clr_ty(g.ret_ty), ASSEMBLY, fi, ps.join(", ")
        )));
        match w_of(g.ret_ty) {
            W::I32 => { code.push(CilOp::ConvI8); }
            W::F => { code.push(CilOp::ConvI8FromR8); }
            _ => {}
        }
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

fn load_i64(code: &mut Vec<CilOp>, r: VReg, lname: &dyn Fn(VReg) -> String, w: &dyn Fn(VReg) -> W) {
    code.push(CilOp::Ldloc(lname(r)));
    match w(r) {
        W::I32 => code.push(CilOp::ConvI8),
        W::F => code.push(CilOp::ConvI8FromR8),
        W::I64 => {}
    }
}

/// `int64 __clo_call(int64 code, int64[] args)` — dispatches a closure call: code selects fN,
/// args[] carries [captures..., explicit args...].
fn clr_closure_dispatcher(p: &MProgram) -> ClrMethod {
    let mut code: Vec<CilOp> = Vec::new();
    for (fi, g) in p.funcs.iter().enumerate() {
        let skip = format!("clo_skip_{fi}");
        code.push(CilOp::Ldarg(0));
        code.push(CilOp::LdcI8(fi as i64));
        code.push(CilOp::BneUn(skip.clone()));
        for (k, t) in g.param_tys.iter().enumerate() {
            code.push(CilOp::Ldarg(1));
            code.push(CilOp::LdcI8(k as i64)); code.push(CilOp::ConvI4);
            code.push(CilOp::LdelemI8);
            match w_of(*t) {
                W::I32 => { code.push(CilOp::ConvI4); }
                _ => {}
            }
        }
        let ps: Vec<&str> = g.param_tys.iter().map(|t| clr_ty(*t)).collect();
        code.push(CilOp::Call(format!("{} {}::f{}({})", clr_ty(g.ret_ty), ASSEMBLY, fi, ps.join(", "))));
        match w_of(g.ret_ty) {
            W::I32 => { code.push(CilOp::ConvI8); }
            W::F => { code.push(CilOp::ConvI8FromR8); }
            _ => {}
        }
        code.push(CilOp::Ret);
        code.push(CilOp::Label(skip));
    }
    code.push(CilOp::LdcI8(0));
    code.push(CilOp::Ret);
    ClrMethod {
        name: String::from("__clo_call"),
        is_static: true,
        params: alloc::vec![String::from("int64"), String::from("int64[]")],
        ret: String::from("int64"),
        max_stack: 64,
        locals: Vec::new(),
        code,
        entry: false,
    }
}

/// `int64 __linq_sum(int64 list)`: CLR's backend-specific implementation of the portable
/// `std/list/sum` foreign symbol: copy the list block (arena `[len][cap][data]`) into a managed
/// `int64[]` and sum it with CLR LINQ `System.Linq.Enumerable.Sum`. The IR never mentions LINQ.
fn linq_helper_sum() -> ClrMethod {
    use CilOp::*;
    let code = alloc::vec![
        // len = arena8[list >> 3]
        Ldsfld(String::from("int64[] EasyProgram::arena8")),
        Ldarg(0), LdcI4(3), Shr, ConvI4,
        LdelemI8,
        Stloc(String::from("len")),
        // arr = new int64[(int32)len]
        Ldloc(String::from("len")), ConvI4,
        NewarrI8,
        Stloc(String::from("arr")),
        // i = 0
        LdcI4(0), ConvI8, Stloc(String::from("i")),
        // loop:
        Label(String::from("lp")),
        Ldloc(String::from("i")),
        Ldloc(String::from("len")),
        Clt,
        Brfalse(String::from("done")),
        // arr[(int)i] = arena8[ ((data>>3) + i) ]
        Ldloc(String::from("arr")),
        Ldloc(String::from("i")), ConvI4,
        Ldsfld(String::from("int64[] EasyProgram::arena8")),
        // data word index = arena8[(list>>3)+2] >> 3
        Ldsfld(String::from("int64[] EasyProgram::arena8")),
        Ldarg(0), LdcI4(3), Shr, ConvI4,
        LdcI4(2), Add,
        LdelemI8,
        LdcI4(3), Shr, ConvI4,
        Ldloc(String::from("i")), ConvI4,
        Add,
        LdelemI8,
        StelemI8,
        // i = i + 1
        Ldloc(String::from("i")), LdcI8(1), Add, Stloc(String::from("i")),
        Br(String::from("lp")),
        Label(String::from("done")),
        // Enumerable.Sum(arr)
        Ldloc(String::from("arr")),
        Call(String::from("int64 [System.Core]System.Linq.Enumerable::Sum(class [mscorlib]System.Collections.Generic.IEnumerable`1<int64>)")),
        Ret,
    ];
    ClrMethod {
        name: String::from("__linq_sum"), is_static: true,
        params: alloc::vec![String::from("int64")],
        ret: String::from("int64"), max_stack: 16,
        locals: alloc::vec![
            (String::from("len"), String::from("int64")),
            (String::from("arr"), String::from("int64[]")),
            (String::from("i"), String::from("int64")),
        ],
        code, entry: false,
    }
}

/// Indices of MIR functions reachable from the entry (direct calls, runtime linked helpers, and
/// closure dispatcher targets). Unreachable rtlib helpers (e.g. dict ops when a program only uses
/// a list) must not block a target that does not implement their runtime ops.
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
                    // A closure block's code word is a function index; any function may be called
                    // through the closure dispatcher, so keep all of them reachable.
                    MInst::CallClosure { .. } => {
                        for k in 0..p.funcs.len() { stack.push(k); }
                    }
                    _ => {}
                }
            }
        }
    }
    seen
}
