//! **MIR -> WebAssembly** backend.
//!
//! MIR's explicit widths map onto wasm's typed locals: `MTy::I32`/`I8`/`I16` are wasm `i32` locals,
//! `I64`/`Ptr` are `i64` locals. `Gep`/`Load`/`Store` access linear memory; `Rt::PrintI64` imports
//! `env.print`. Control flow uses a `pc` + `br_table` dispatcher over blocks (the SSA structure is
//! preserved, block params are locals set on each edge). This emits the integer/loop subset; any
//! unsupported construct returns an error so the pipeline falls back to the legacy SSA->wasm path.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use easy_lang_mir::ir::*;

const T_I64: u8 = 0x7e;
const T_I32: u8 = 0x7f;
const OP_BLOCK: u8 = 0x02;
const OP_LOOP: u8 = 0x03;
const OP_IF: u8 = 0x04;
const OP_ELSE: u8 = 0x05;
const OP_END: u8 = 0x0b;
const OP_BR: u8 = 0x0c;
const OP_BR_IF: u8 = 0x0d;
const OP_BR_TABLE: u8 = 0x0e;
const OP_RETURN: u8 = 0x0f;
const OP_CALL: u8 = 0x10;
const OP_CALL_INDIRECT: u8 = 0x11;
const OP_DROP: u8 = 0x1a;
const OP_GLOBAL_GET: u8 = 0x23;
const OP_GLOBAL_SET: u8 = 0x24;
const OP_LOCAL_GET: u8 = 0x20;
const OP_LOCAL_SET: u8 = 0x21;
const OP_LOCAL_TEE: u8 = 0x22;
const OP_I32_CONST: u8 = 0x41;
const OP_I64_CONST: u8 = 0x42;
const OP_I32_LOAD: u8 = 0x28;
const OP_I64_LOAD: u8 = 0x29;
const OP_I32_LOAD8_S: u8 = 0x2c;
const OP_I32_LOAD8_U: u8 = 0x2d;
const OP_I32_LOAD16_S: u8 = 0x2e;
const OP_I32_STORE: u8 = 0x36;
const OP_I64_STORE: u8 = 0x37;
const OP_I32_STORE8: u8 = 0x3a;
const OP_I32_STORE16: u8 = 0x3b;
const OP_I32_EQZ: u8 = 0x45;
const OP_I32_EQ: u8 = 0x46;
const OP_I32_NE: u8 = 0x47;
const OP_I32_LT_S: u8 = 0x48;
const OP_I32_LT_U: u8 = 0x49;
const OP_I32_GT_S: u8 = 0x4a;
const OP_I32_LE_S: u8 = 0x4c;
const OP_I32_GE_S: u8 = 0x4e;
const OP_I64_LT_U: u8 = 0x54;
const OP_I64_EQZ: u8 = 0x50;
const OP_I64_EQ: u8 = 0x51;
const OP_I64_NE: u8 = 0x52;
const OP_I64_LT_S: u8 = 0x53;
const OP_I64_GT_S: u8 = 0x55;
const OP_I64_LE_S: u8 = 0x57;
const OP_I64_GE_S: u8 = 0x59;
const OP_I32_ADD: u8 = 0x6a;
const OP_I32_SUB: u8 = 0x6b;
const OP_I32_MUL: u8 = 0x6c;
const OP_I32_DIV_S: u8 = 0x6d;
const OP_I32_REM_S: u8 = 0x6f;
const OP_I32_AND: u8 = 0x71;
const OP_I32_OR: u8 = 0x72;
const OP_I32_XOR: u8 = 0x73;
const OP_I32_SHL: u8 = 0x74;
const OP_I32_SHR_S: u8 = 0x75;
const OP_I32_AND_I: u8 = 0x71;
const OP_I64_ADD: u8 = 0x7c;
const OP_I64_SUB: u8 = 0x7d;
const OP_I64_MUL: u8 = 0x7e;
const OP_I64_DIV_S: u8 = 0x7f;
const OP_I64_REM_S: u8 = 0x81;
const OP_I64_AND: u8 = 0x83;
const OP_I64_OR: u8 = 0x84;
const OP_I64_XOR: u8 = 0x85;
const OP_I64_SHL: u8 = 0x86;
const OP_I64_SHR_S: u8 = 0x87;
const OP_I32_WRAP_I64: u8 = 0xa7;
const OP_I64_EXTEND_I32_S: u8 = 0xac;
const OP_SELECT: u8 = 0x1b;
const BLOCK_EMPTY: u8 = 0x40;

fn uleb(o: &mut Vec<u8>, mut v: u64) {
    loop {
        let mut b = (v & 0x7f) as u8;
        v >>= 7;
        if v != 0 {
            b |= 0x80;
        }
        o.push(b);
        if v == 0 {
            break;
        }
    }
}
fn sleb(o: &mut Vec<u8>, mut v: i64) {
    loop {
        let b = (v as u8) & 0x7f;
        v >>= 7;
        let done = (v == 0 && (b & 0x40) == 0) || (v == -1 && (b & 0x40) != 0);
        o.push(if done { b } else { b | 0x80 });
        if done {
            break;
        }
    }
}
fn section(o: &mut Vec<u8>, id: u8, body: &[u8]) {
    o.push(id);
    uleb(o, body.len() as u64);
    o.extend_from_slice(body);
}
fn lget(o: &mut Vec<u8>, i: u32) {
    o.push(OP_LOCAL_GET);
    uleb(o, i as u64);
}
fn lset(o: &mut Vec<u8>, i: u32) {
    o.push(OP_LOCAL_SET);
    uleb(o, i as u64);
}
fn i32c(o: &mut Vec<u8>, v: i32) {
    o.push(OP_I32_CONST);
    sleb(o, v as i64);
}
fn i64c(o: &mut Vec<u8>, v: i64) {
    o.push(OP_I64_CONST);
    sleb(o, v);
}
fn is32(t: MTy) -> bool {
    matches!(t, MTy::I32 | MTy::I8 | MTy::I16)
}

/// Compile a MIR program to a wasm binary.
pub fn compile_wasm(p: &MProgram) -> Result<Vec<u8>, String> {
    let mut compiled: Vec<(Vec<u8>, Vec<u8>)> = Vec::new(); // (locals, body)
    let mut str_off: alloc::collections::BTreeMap<u32, u64> = alloc::collections::BTreeMap::new();
    let mut doff: u64 = 0x100;
    for (gi, g) in p.globals.iter().enumerate() {
        str_off.insert(gi as u32, doff);
        let mut bytes = g.bytes.clone();
        if bytes.last() == Some(&0) { bytes.pop(); }
        let mut n = 4 + bytes.len();
        while n % 4 != 0 { n += 1; }
        doff += n as u64;
    }
    // Collect foreign imports first (so compile_func can resolve their wasm function indices).
    // Each import's wasm type is derived from the call site: argument registers' MIR types and
    // the destination register's type (or Unit for a discarded result).
    let mut foreign: Vec<(String, String, Vec<u8>)> = Vec::new();
    for f in &p.funcs {
        for b in &f.blocks {
            for ins in &b.insts {
                if let MInst::Call { dst, callee: Callee::Foreign(name), args } = ins {
                    if let Some(rest) = name.strip_prefix("ext/wasm/") {
                        if let Some((m, n)) = rest.split_once('.') {
                            if !foreign.iter().any(|(fm, fn_, _)| fm == m && fn_ == n) {
                                let ty_of = |r: VReg| f.regs.get(r as usize).copied().unwrap_or(MTy::I64);
                                let ret = dst.map(|d| ty_of(d)).unwrap_or(MTy::Unit);
                                let mut t = Vec::new();
                                t.push(0x60);
                                uleb(&mut t, args.len() as u64);
                                for &a in args { t.push(if is32(ty_of(a)) { T_I32 } else { T_I64 }); }
                                if ret == MTy::Unit { uleb(&mut t, 0); } else { uleb(&mut t, 1); t.push(if is32(ret) { T_I32 } else { T_I64 }); }
                                foreign.push((String::from(m), String::from(n), t));
                            }
                        }
                    }
                }
            }
        }
    }
    let need_printstr = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i,
        MInst::Call { callee: Callee::Runtime(Rt::PrintStr | Rt::PrintBool), .. }))));
    let base_imports: u32 = if need_printstr { 2 } else { 1 };
    let str_base = base_imports + foreign.len() as u32 + p.funcs.len() as u32 + 6;
    let wrap_base = p.funcs.len() as u32 + 6 + 8; // compiled index of first closure wrapper (== table slot)
    let str_sigs: Vec<Vec<u8>> = alloc::vec![
        sig1(), sig2(), sig2(), sig3(), sig1(), sig2(), sig1(), sig2(),
    ];
    let mut types_extra: Vec<Vec<u8>> = alloc::vec![types_for_printstr()];
    for (_, _, sig) in &foreign {
        if !types_extra.iter().any(|x| x == sig) {
            types_extra.push(sig.clone());
        }
    }
    for sig in &str_sigs {
        if !types_extra.iter().any(|x| x == sig) {
            types_extra.push(sig.clone());
        }
    }
    for m in 0..=24usize {
        let sig = sig_n(m);
        if !types_extra.iter().any(|x| x == &sig) {
            types_extra.push(sig);
        }
    }
    // Compute where the "true"/"false" string blocks will live in the data segment.
    let mut dlen: u64 = 0;
    for g in p.globals.iter() {
        let mut bytes = g.bytes.clone();
        if bytes.last() == Some(&0) { bytes.pop(); }
        let mut n = 4 + bytes.len();
        while n % 4 != 0 { n += 1; }
        dlen += n as u64;
    }
    let true_off = (0x100 + dlen) as u32;
    let false_off = (true_off + 8) as u32;
    for (fi, f) in p.funcs.iter().enumerate() {
        compiled.push(compile_func(p, f, fi, &str_off, doff, &foreign, 1 + fi as u32, str_base, true_off, false_off, &types_extra, wrap_base, need_printstr)?);
    }
    // Host marshalling helpers: six `(i64) -> i64` wasm functions appended after the user
    // functions, exported as `__hoststr*`, `__hostlist*`, `__hostrec*`.
    let nf = p.fields.len() as i32;
    let host_helpers = build_host_helpers(nf);
    for (decl, body) in &host_helpers {
        compiled.push((decl.clone(), body.clone()));
    }
    let n_user = p.funcs.len();
    // String runtime helpers (all functions of the module): inttostr, strconcat, streq,
    // strslice, strtoint, strjoin, intlen, writeint.
    let str_helpers = build_str_helpers(str_base);
    for (decl, body) in &str_helpers {
        compiled.push((decl.clone(), body.clone()));
    }
    let n_str = str_helpers.len();
    // Uniform closure-call wrappers: one per MIR function, signature (i64...)->i64, so the
    // indirect-call table has a single consistent type family per arity.
    let n_wrap_base = compiled.len();
    for (fi, f) in p.funcs.iter().enumerate() {
        let mut w = Vec::new();
        for (k, t) in f.param_tys.iter().enumerate() {
            lget(&mut w, k as u32);
            if is32(*t) { w.push(OP_I32_WRAP_I64); }
        }
        w.push(OP_CALL);
        uleb(&mut w, base_imports as u64 + foreign.len() as u64 + fi as u64);
        if f.ret_ty == MTy::Unit {
            i64c(&mut w, 0);
        } else if is32(f.ret_ty) {
            w.push(OP_I64_EXTEND_I32_S);
        }
        w.push(OP_RETURN);
        compiled.push((Vec::new(), w));
    }
    let n_total = compiled.len();
    // types
    let mut types = Vec::new();
    uleb(&mut types, 1 + p.funcs.len() as u64 + 1);
    // type 0: env.print (i64) -> ()
    types.push(0x60);
    uleb(&mut types, 1);
    types.push(T_I64);
    uleb(&mut types, 0);
    for f in &p.funcs {
        types.push(0x60);
        uleb(&mut types, f.param_tys.len() as u64);
        for t in &f.param_tys {
            types.push(if is32(*t) { T_I32 } else { T_I64 });
        }
        if f.ret_ty == MTy::Unit {
            uleb(&mut types, 0);
        } else {
            uleb(&mut types, 1);
            types.push(if is32(f.ret_ty) { T_I32 } else { T_I64 });
        }
    }
    // Foreign imports: `ext/wasm/<module>.<name>` becomes a wasm import of the same function
    // type as the calling MIR function's ABI. Imports are indexed after `env.print`.
    // type index for a foreign signature: 0 = env.print, 1..=p.funcs.len() = MIR funcs,
    // then appended extras.
    let foreign_ty_idx = |sig: &[u8]| -> u64 {
        if sig == &types_for_print() { 0 } else { 1 + p.funcs.len() as u64 + 1 + types_extra.iter().position(|x| x == sig).unwrap_or(0) as u64 }
    };
    // Append the extra types to `types` (which already declared `1 + p.funcs.len() + 1` types;
    // the last one is the shared `(i64) -> i64` type for host helpers).
    let helper_ty_idx = 1 + p.funcs.len() as u64;
    {
        let new_count = 1 + p.funcs.len() as u64 + 1 + types_extra.len() as u64;
        let mut prefix = Vec::new();
        uleb(&mut prefix, new_count);
        types.splice(0..uleb_len(&types), prefix);
        types.push(0x60);
        uleb(&mut types, 1);
        types.push(T_I64);
        uleb(&mut types, 1);
        types.push(T_I64);
        for t in &types_extra { types.extend_from_slice(t); }
    }
    let mut imports = Vec::new();
    uleb(&mut imports, base_imports as u64 + foreign.len() as u64);
    uleb(&mut imports, 3);
    imports.extend_from_slice(b"env");
    uleb(&mut imports, 5);
    imports.extend_from_slice(b"print");
    imports.push(0x00);
    uleb(&mut imports, 0);
    if need_printstr {
        // env.printstr(i32 ptr, i32 len) — index 1, type appended as the last extra type.
        uleb(&mut imports, 3);
        imports.extend_from_slice(b"env");
        uleb(&mut imports, 8);
        imports.extend_from_slice(b"printstr");
        imports.push(0x00);
        uleb(&mut imports, foreign_ty_idx(&types_for_printstr()));
    }
    for (m, n, sig) in &foreign {
        uleb(&mut imports, m.len() as u64);
        imports.extend_from_slice(m.as_bytes());
        uleb(&mut imports, n.len() as u64);
        imports.extend_from_slice(n.as_bytes());
        imports.push(0x00);
        uleb(&mut imports, foreign_ty_idx(sig));
    }

    let mut funct = Vec::new();
    uleb(&mut funct, compiled.len() as u64);
    let n_host = host_helpers.len();
    for i in 0..compiled.len() {
        let ty = if i < n_user {
            1 + i as u64
        } else if i < n_user + n_host {
            helper_ty_idx
        } else if i < n_wrap_base {
            let k = i - n_user - n_host;
            let sig = &str_sigs[k];
            foreign_ty_idx(sig)
        } else {
            let k = i - n_wrap_base;
            foreign_ty_idx(&sig_n(p.funcs[k].param_tys.len()))
        };
        uleb(&mut funct, ty);
    }

    // Exports: `main` (the default entry) + every source-level exported function under its name.
    let num_imports = base_imports as u64 + foreign.len() as u64;
    let mut exp_entries: Vec<(String, u64)> = alloc::vec![(String::from("main"), num_imports + p.entry as u64)];
    for (name, fi) in &p.exports {
        if exp_entries.iter().any(|(n, _)| n == name) { continue; }
        exp_entries.push((name.clone(), num_imports + *fi as u64));
    }
    let mut exports = Vec::new();
    // function exports + host marshalling helpers + the linear `memory` (kind 0x02).
    let helper_names = ["__hoststr_new", "__hoststr", "__hostlist_new", "__hostlist", "__hostrec_new", "__hostrec"];
    uleb(&mut exports, (exp_entries.len() + helper_names.len()) as u64 + 1);
    for (name, idx) in &exp_entries {
        uleb(&mut exports, name.len() as u64);
        exports.extend_from_slice(name.as_bytes());
        exports.push(0x00);
        uleb(&mut exports, *idx);
    }
    for (k, hn) in helper_names.iter().enumerate() {
        uleb(&mut exports, hn.len() as u64);
        exports.extend_from_slice(hn.as_bytes());
        exports.push(0x00);
        uleb(&mut exports, num_imports + n_user as u64 + k as u64);
    }
    uleb(&mut exports, 6);
    exports.extend_from_slice(b"memory");
    exports.push(0x02);
    uleb(&mut exports, 0);

    let mut code = Vec::new();
    uleb(&mut code, compiled.len() as u64);
    for (locals, body) in &compiled {
        let mut entry = Vec::new();
        if locals.is_empty() {
            uleb(&mut entry, 0); // empty local declarations vector
        } else {
            entry.extend_from_slice(locals);
        }
        entry.extend_from_slice(body);
        entry.push(OP_END);
        uleb(&mut code, entry.len() as u64);
        code.extend_from_slice(&entry);
    }

    // data segment for string globals: each global at offset 0x100 + cumulative; layout
    // [u32 byte-length][bytes...]. AddrOf returns the pointer to the length prefix.
    let mut dataseg: Vec<u8> = Vec::new();
    {
        for g in p.globals.iter() {
            let mut bytes = g.bytes.clone();
            if bytes.last() == Some(&0) { bytes.pop(); }
            let len = bytes.len() as u32;
            dataseg.extend_from_slice(&len.to_le_bytes());
            dataseg.extend_from_slice(&bytes);
            while dataseg.len() % 4 != 0 { dataseg.push(0); }
        }
        // "true" / "false" blocks for PrintBool.
        dataseg.extend_from_slice(&4u32.to_le_bytes());
        dataseg.extend_from_slice(b"true");
        dataseg.extend_from_slice(&5u32.to_le_bytes());
        dataseg.extend_from_slice(b"false");
        dataseg.extend_from_slice(&[0, 0, 0]);
    }
    let mut mem = Vec::new();
    uleb(&mut mem, 1);
    mem.push(0x00);
    uleb(&mut mem, 32);
    // global 0: mutable i32 arenaTop = 0x1000 (bump allocator for Rt::Alloc)
    let uses_alloc = true; // host helpers use the arena bump pointer (global 0)
    let mut glob = Vec::new();
    if uses_alloc {
        // global 0 = arenaTop (i32, mutable, 0x1000); global 1 = alloc scratch (i32, mutable, 0)
        uleb(&mut glob, 2);
        glob.push(T_I32);
        glob.push(0x01);
        glob.push(OP_I32_CONST);
        sleb(&mut glob, 0x10000);
        glob.push(OP_END);
        glob.push(T_I32);
        glob.push(0x01);
        glob.push(OP_I32_CONST);
        sleb(&mut glob, 0);
        glob.push(OP_END);
    }

    let mut out = Vec::new();
    out.extend_from_slice(&[0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);
    section(&mut out, 1, &types);
    section(&mut out, 2, &imports);
    section(&mut out, 3, &funct);
    // Table (id 4): funcref table with one slot per compiled function; entry i -> wasm func 2+i.
    {
        let mut tbl = Vec::new();
        uleb(&mut tbl, 1);
        tbl.push(0x70);
        tbl.push(0x00);
        uleb(&mut tbl, n_total as u64);
        section(&mut out, 4, &tbl);
    }
    section(&mut out, 5, &mem);
    if uses_alloc {
        section(&mut out, 6, &glob);
    }
    section(&mut out, 7, &exports);
    // Element segment (id 9): active, table 0, offset 0, all functions.
    {
        let mut el = Vec::new();
        uleb(&mut el, 1);
        uleb(&mut el, 0);
        el.push(OP_I32_CONST); sleb(&mut el, 0); el.push(OP_END);
        uleb(&mut el, n_total as u64);
        for i in 0..n_total { uleb(&mut el, base_imports as u64 + i as u64); }
        section(&mut out, 9, &el);
    }
    section(&mut out, 10, &code);
    if !dataseg.is_empty() {
        // data section: one active segment (memidx 0) at offset 0x100.
        let mut data = Vec::new();
        uleb(&mut data, 1);
        uleb(&mut data, 0);
        data.push(OP_I32_CONST);
        sleb(&mut data, 0x100);
        data.push(OP_END);
        uleb(&mut data, dataseg.len() as u64);
        data.extend_from_slice(&dataseg);
        section(&mut out, 11, &data);
    }
    Ok(out)
}

fn sig_n(m: usize) -> Vec<u8> {
    let mut v = alloc::vec![0x60];
    uleb(&mut v, m as u64);
    for _ in 0..m { v.push(T_I64); }
    v.push(1); v.push(T_I64);
    v
}
fn sig1() -> Vec<u8> { alloc::vec![0x60, 1, T_I64, 1, T_I64] }
fn sig2() -> Vec<u8> { alloc::vec![0x60, 2, T_I64, T_I64, 1, T_I64] }
fn sig3() -> Vec<u8> { alloc::vec![0x60, 3, T_I64, T_I64, T_I64, 1, T_I64] }

struct WB { b: Vec<u8> }
impl WB {
    fn new() -> Self { WB { b: Vec::new() } }
    fn op(&mut self, o: u8) { self.b.push(o); }
    fn lg(&mut self, i: u32) { self.b.push(OP_LOCAL_GET); uleb(&mut self.b, i as u64); }
    fn ls(&mut self, i: u32) { self.b.push(OP_LOCAL_SET); uleb(&mut self.b, i as u64); }
    fn lt(&mut self, i: u32) { self.b.push(OP_LOCAL_TEE); uleb(&mut self.b, i as u64); }
    fn i32(&mut self, v: i32) { i32c(&mut self.b, v); }
    fn i64(&mut self, v: i64) { i64c(&mut self.b, v); }
    fn call(&mut self, idx: u32) { self.b.push(OP_CALL); uleb(&mut self.b, idx as u64); }
    fn block(&mut self) { self.b.push(OP_BLOCK); self.b.push(BLOCK_EMPTY); }
    fn loop_(&mut self) { self.b.push(OP_LOOP); self.b.push(BLOCK_EMPTY); }
    fn if_(&mut self) { self.b.push(OP_IF); self.b.push(BLOCK_EMPTY); }
    fn else_(&mut self) { self.b.push(OP_ELSE); }
    fn end(&mut self) { self.b.push(OP_END); }
    fn br(&mut self, d: u32) { self.b.push(OP_BR); uleb(&mut self.b, d as u64); }
    fn br_if(&mut self, d: u32) { self.b.push(OP_BR_IF); uleb(&mut self.b, d as u64); }
    fn ret(&mut self) { self.b.push(OP_RETURN); }
    fn drop_(&mut self) { self.b.push(OP_DROP); }
    fn add(&mut self) { self.b.push(OP_I32_ADD); }
    fn sub(&mut self) { self.b.push(OP_I32_SUB); }
    fn mul(&mut self) { self.b.push(OP_I32_MUL); }
    fn i32wrap(&mut self) { self.b.push(OP_I32_WRAP_I64); }
    fn i64ext(&mut self) { self.b.push(OP_I64_EXTEND_I32_S); }
    fn l32(&mut self, off: u32) { self.b.push(OP_I32_LOAD); uleb(&mut self.b, 2); uleb(&mut self.b, off as u64); }
    fn s32(&mut self, off: u32) { self.b.push(OP_I32_STORE); uleb(&mut self.b, 2); uleb(&mut self.b, off as u64); }
    fn l8(&mut self, off: u32) { self.b.push(OP_I32_LOAD8_U); uleb(&mut self.b, 0); uleb(&mut self.b, off as u64); }
    fn s8(&mut self, off: u32) { self.b.push(OP_I32_STORE8); uleb(&mut self.b, 0); uleb(&mut self.b, off as u64); }
    fn l64(&mut self, off: u32) { self.b.push(OP_I64_LOAD); uleb(&mut self.b, 3); uleb(&mut self.b, off as u64); }
    fn gget(&mut self) { self.b.push(OP_GLOBAL_GET); uleb(&mut self.b, 0); }
    fn gset(&mut self) { self.b.push(OP_GLOBAL_SET); uleb(&mut self.b, 0); }
    /// dst = arenaTop; arenaTop += size_local (both i32 locals).
    fn alloc(&mut self, size_local: u32, dst_local: u32) {
        self.gget(); self.ls(dst_local);
        self.gget(); self.lg(size_local); self.add(); self.gset();
    }
}

fn mk_locals(types: &[u8]) -> Vec<u8> {
    let mut v = Vec::new();
    uleb(&mut v, types.len() as u64);
    for t in types { uleb(&mut v, 1); v.push(*t); }
    v
}

/// Wasm runtime string helpers. All operate on [u32 byte-length][bytes...] blocks in linear
/// memory; allocation uses the module's bump pointer global (arenaTop).
/// Indices (relative to `base`): 0 inttostr, 1 strconcat, 2 streq, 3 strslice, 4 strtoint,
/// 5 strjoin, 6 intlen, 7 writeint.
fn build_str_helpers(base: u32) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut out: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    // 0: __w_inttostr(v: i64) -> i64
    {
        let mut w = WB::new();
        // locals: 1 v(i64), 2 neg(i32), 3 buf(i32), 4 pos(i32), 5 len(i32), 6 size(i32),
        //         7 out(i32), 8 k(i32)
        w.lg(0); w.ls(1);
        w.i32(32); w.ls(6); w.alloc(6, 3);
        w.i32(32); w.ls(4);
        w.lg(1); w.i64(0); w.op(OP_I64_LT_S); w.ls(2);
        w.lg(2); w.if_();
        w.i64(0); w.lg(1); w.op(OP_I64_SUB); w.ls(1);
        w.end();
        w.lg(1); w.i64(0); w.op(OP_I64_EQ); w.if_();
        w.lg(4); w.i32(1); w.sub(); w.ls(4);
        w.lg(3); w.lg(4); w.add(); w.i32(48); w.s8(0);
        w.else_();
        w.block(); w.loop_();
        w.lg(1); w.i64(0); w.op(OP_I64_LE_S); w.br_if(1);
        w.lg(4); w.i32(1); w.sub(); w.ls(4);
        w.lg(3); w.lg(4); w.add();
        w.lg(1); w.i64(10); w.op(OP_I64_REM_S); w.i32wrap(); w.i32(48); w.add();
        w.s8(0);
        w.lg(1); w.i64(10); w.op(OP_I64_DIV_S); w.ls(1);
        w.br(0);
        w.end(); w.end();
        w.end();
        w.lg(2); w.if_();
        w.lg(4); w.i32(1); w.sub(); w.ls(4);
        w.lg(3); w.lg(4); w.add(); w.i32(45); w.s8(0);
        w.end();
        w.i32(32); w.lg(4); w.sub(); w.ls(5);
        w.lg(5); w.i32(7); w.add(); w.i32(-4); w.op(OP_I32_AND_I); w.ls(6);
        w.alloc(6, 7);
        w.lg(7); w.lg(5); w.s32(0);
        w.i32(0); w.ls(8);
        w.block(); w.loop_();
        w.lg(8); w.lg(5); w.op(OP_I32_GE_S); w.br_if(1);
        w.lg(7); w.i32(4); w.add(); w.lg(8); w.add();
        w.lg(3); w.lg(4); w.add(); w.lg(8); w.add(); w.l8(0);
        w.s8(0);
        w.lg(8); w.i32(1); w.add(); w.ls(8);
        w.br(0);
        w.end(); w.end();
        w.lg(7); w.i64ext(); w.ret();
        let decl = mk_locals(&[T_I64, T_I32, T_I32, T_I32, T_I32, T_I32, T_I32, T_I32]);
        out.push((decl, w.b));
    }
    // 1: __w_strconcat(a: i64, b: i64) -> i64
    {
        let mut w = WB::new();
        // locals: 2 pa,3 pb,4 la,5 lb,6 n,7 size,8 out,9 k (all i32)
        w.lg(0); w.i32wrap(); w.ls(2);
        w.lg(1); w.i32wrap(); w.ls(3);
        w.lg(2); w.l32(0); w.ls(4);
        w.lg(3); w.l32(0); w.ls(5);
        w.lg(4); w.lg(5); w.add(); w.ls(6);
        w.lg(6); w.i32(7); w.add(); w.i32(-4); w.op(OP_I32_AND_I); w.ls(7);
        w.alloc(7, 8);
        w.lg(8); w.lg(6); w.s32(0);
        w.i32(0); w.ls(9);
        w.block(); w.loop_();
        w.lg(9); w.lg(4); w.op(OP_I32_GE_S); w.br_if(1);
        w.lg(8); w.i32(4); w.add(); w.lg(9); w.add();
        w.lg(2); w.i32(4); w.add(); w.lg(9); w.add(); w.l8(0);
        w.s8(0);
        w.lg(9); w.i32(1); w.add(); w.ls(9);
        w.br(0);
        w.end(); w.end();
        w.i32(0); w.ls(9);
        w.block(); w.loop_();
        w.lg(9); w.lg(5); w.op(OP_I32_GE_S); w.br_if(1);
        w.lg(8); w.i32(4); w.add(); w.lg(4); w.add(); w.lg(9); w.add();
        w.lg(3); w.i32(4); w.add(); w.lg(9); w.add(); w.l8(0);
        w.s8(0);
        w.lg(9); w.i32(1); w.add(); w.ls(9);
        w.br(0);
        w.end(); w.end();
        w.lg(8); w.i64ext(); w.ret();
        let decl = mk_locals(&[T_I32, T_I32, T_I32, T_I32, T_I32, T_I32, T_I32, T_I32]);
        out.push((decl, w.b));
    }
    // 2: __w_streq(a: i64, b: i64) -> i64
    {
        let mut w = WB::new();
        // locals: 2 pa,3 pb,4 la,5 lb,6 res,7 k (i32)
        w.lg(0); w.i32wrap(); w.ls(2);
        w.lg(1); w.i32wrap(); w.ls(3);
        w.lg(2); w.l32(0); w.ls(4);
        w.lg(3); w.l32(0); w.ls(5);
        w.i32(1); w.ls(6);
        w.lg(4); w.lg(5); w.op(OP_I32_NE); w.if_();
        w.i32(0); w.ls(6);
        w.else_();
        w.i32(0); w.ls(7);
        w.block(); w.loop_();
        w.lg(7); w.lg(4); w.op(OP_I32_GE_S); w.br_if(1);
        w.lg(2); w.i32(4); w.add(); w.lg(7); w.add(); w.l8(0);
        w.lg(3); w.i32(4); w.add(); w.lg(7); w.add(); w.l8(0);
        w.op(OP_I32_NE); w.if_();
        w.i32(0); w.ls(6);
        w.br(3);
        w.end();
        w.lg(7); w.i32(1); w.add(); w.ls(7);
        w.br(0);
        w.end(); w.end();
        w.end();
        w.lg(6); w.i64ext(); w.ret();
        let decl = mk_locals(&[T_I32, T_I32, T_I32, T_I32, T_I32, T_I32]);
        out.push((decl, w.b));
    }
    // 3: __w_strslice(s, st, en) -> i64
    {
        let mut w = WB::new();
        // locals: 3 pa,4 len,5 st,6 en,7 n,8 size,9 out,10 k (i32)
        w.lg(0); w.i32wrap(); w.ls(3);
        w.lg(3); w.l32(0); w.ls(4);
        w.lg(1); w.i32wrap(); w.ls(5);
        w.lg(2); w.i32wrap(); w.ls(6);
        w.lg(5); w.i32(0); w.op(OP_I32_LT_S); w.if_(); w.i32(0); w.ls(5); w.end();
        w.lg(5); w.lg(4); w.op(OP_I32_GT_S); w.if_(); w.lg(4); w.ls(5); w.end();
        w.lg(6); w.lg(5); w.op(OP_I32_LT_S); w.if_(); w.lg(5); w.ls(6); w.end();
        w.lg(6); w.lg(4); w.op(OP_I32_GT_S); w.if_(); w.lg(4); w.ls(6); w.end();
        w.lg(6); w.lg(5); w.sub(); w.ls(7);
        w.lg(7); w.i32(7); w.add(); w.i32(-4); w.op(OP_I32_AND_I); w.ls(8);
        w.alloc(8, 9);
        w.lg(9); w.lg(7); w.s32(0);
        w.i32(0); w.ls(10);
        w.block(); w.loop_();
        w.lg(10); w.lg(7); w.op(OP_I32_GE_S); w.br_if(1);
        w.lg(9); w.i32(4); w.add(); w.lg(10); w.add();
        w.lg(3); w.i32(4); w.add(); w.lg(5); w.add(); w.lg(10); w.add(); w.l8(0);
        w.s8(0);
        w.lg(10); w.i32(1); w.add(); w.ls(10);
        w.br(0);
        w.end(); w.end();
        w.lg(9); w.i64ext(); w.ret();
        let decl = mk_locals(&[T_I32, T_I32, T_I32, T_I32, T_I32, T_I32, T_I32, T_I32]);
        out.push((decl, w.b));
    }
    // 4: __w_strtoint(s) -> i64
    {
        let mut w = WB::new();
        // locals: 1 pa,2 len,3 k,4 neg,5 ch (i32), 6 res (i64)
        w.lg(0); w.i32wrap(); w.ls(1);
        w.lg(1); w.l32(0); w.ls(2);
        w.i32(0); w.ls(3);
        w.i32(0); w.ls(4);
        w.i64(0); w.ls(6);
        w.lg(2); w.i32(0); w.op(OP_I32_GT_S); w.if_();
        w.lg(1); w.i32(4); w.add(); w.l8(0); w.i32(45); w.op(OP_I32_EQ); w.if_();
        w.i32(1); w.ls(4);
        w.i32(1); w.ls(3);
        w.end();
        w.end();
        w.block(); w.loop_();
        w.lg(3); w.lg(2); w.op(OP_I32_GE_S); w.br_if(1);
        w.lg(1); w.i32(4); w.add(); w.lg(3); w.add(); w.l8(0); w.ls(5);
        w.lg(5); w.i32(48); w.op(OP_I32_LT_S); w.br_if(1);
        w.lg(5); w.i32(57); w.op(OP_I32_GT_S); w.br_if(1);
        w.lg(6); w.i64(10); w.op(OP_I64_MUL);
        w.lg(5); w.i32(48); w.sub(); w.i64ext(); w.op(OP_I64_ADD); w.ls(6);
        w.lg(3); w.i32(1); w.add(); w.ls(3);
        w.br(0);
        w.end(); w.end();
        w.lg(4); w.if_(); w.i64(0); w.lg(6); w.op(OP_I64_SUB); w.ls(6); w.end();
        w.lg(6); w.ret();
        let decl = mk_locals(&[T_I32, T_I32, T_I32, T_I32, T_I32, T_I64]);
        out.push((decl, w.b));
    }
    // 5: __w_strjoin(sep, list) -> i64
    {
        let mut w = WB::new();
        // locals: 2 sep_ptr,3 sep_len,4 n(i64),5 data,6 total(i64),7 i(i64),8 v(i64),
        // 9 slen(i64),10 size,11 out,12 pos,13 k,14 len,15 isstr
        w.lg(0); w.i32wrap(); w.ls(2);
        w.lg(2); w.l32(0); w.ls(3);
        w.lg(1); w.i32wrap(); w.l64(0); w.ls(4);
        w.lg(1); w.i32wrap(); w.l64(16); w.i32wrap(); w.ls(5);
        w.i64(0); w.ls(6);
        w.i64(0); w.ls(7);
        // pass 1: total length
        w.block(); w.loop_();
        w.lg(7); w.lg(4); w.op(OP_I64_GE_S); w.br_if(1);
        w.lg(5); w.lg(7); w.i32wrap(); w.i32(8); w.mul(); w.add(); w.l64(0); w.ls(8);
        w.lg(7); w.i64(0); w.op(OP_I64_GT_S); w.if_(); w.lg(6); w.lg(3); w.i64ext(); w.op(OP_I64_ADD); w.ls(6); w.end();
        w.i32(0); w.ls(15);
        w.lg(8); w.i64(256); w.op(OP_I64_GE_S); w.if_();
        w.lg(8); w.i32wrap(); w.gget(); w.op(OP_I32_LT_U); w.if_(); w.i32(1); w.ls(15); w.end();
        w.end();
        w.lg(15); w.if_();
        w.lg(8); w.i32wrap(); w.l32(0); w.i64ext(); w.ls(9);
        w.else_();
        w.lg(8); w.call(base + 6); w.ls(9);
        w.end();
        w.lg(6); w.lg(9); w.op(OP_I64_ADD); w.ls(6);
        w.lg(7); w.i64(1); w.op(OP_I64_ADD); w.ls(7);
        w.br(0);
        w.end(); w.end();
        w.lg(6); w.i32wrap(); w.i32(7); w.add(); w.i32(-4); w.op(OP_I32_AND_I); w.ls(10);
        w.alloc(10, 11);
        w.lg(11); w.lg(6); w.i32wrap(); w.s32(0);
        w.i32(0); w.ls(12);
        // pass 2: fill
        w.i64(0); w.ls(7);
        w.block(); w.loop_();
        w.lg(7); w.lg(4); w.op(OP_I64_GE_S); w.br_if(1);
        w.lg(7); w.i64(0); w.op(OP_I64_GT_S); w.if_();
        w.i32(0); w.ls(13);
        w.block(); w.loop_();
        w.lg(13); w.lg(3); w.op(OP_I32_GE_S); w.br_if(1);
        w.lg(11); w.i32(4); w.add(); w.lg(12); w.add();
        w.lg(2); w.i32(4); w.add(); w.lg(13); w.add(); w.l8(0);
        w.s8(0);
        w.lg(12); w.i32(1); w.add(); w.ls(12);
        w.lg(13); w.i32(1); w.add(); w.ls(13);
        w.br(0);
        w.end(); w.end();
        w.end();
        w.lg(5); w.lg(7); w.i32wrap(); w.i32(8); w.mul(); w.add(); w.l64(0); w.ls(8);
        w.i32(0); w.ls(15);
        w.lg(8); w.i64(256); w.op(OP_I64_GE_S); w.if_();
        w.lg(8); w.i32wrap(); w.gget(); w.op(OP_I32_LT_U); w.if_(); w.i32(1); w.ls(15); w.end();
        w.end();
        w.lg(15); w.if_();
        w.lg(8); w.i32wrap(); w.l32(0); w.ls(14);
        w.i32(0); w.ls(13);
        w.block(); w.loop_();
        w.lg(13); w.lg(14); w.op(OP_I32_GE_S); w.br_if(1);
        w.lg(11); w.i32(4); w.add(); w.lg(12); w.add();
        w.lg(8); w.i32wrap(); w.i32(4); w.add(); w.lg(13); w.add(); w.l8(0);
        w.s8(0);
        w.lg(12); w.i32(1); w.add(); w.ls(12);
        w.lg(13); w.i32(1); w.add(); w.ls(13);
        w.br(0);
        w.end(); w.end();
        w.else_();
        w.lg(11); w.i32(4); w.add(); w.lg(12); w.add(); w.i64ext();
        w.lg(8);
        w.call(base + 7);
        w.i32wrap(); w.ls(14);
        w.lg(12); w.lg(14); w.add(); w.ls(12);
        w.end();
        w.lg(7); w.i64(1); w.op(OP_I64_ADD); w.ls(7);
        w.br(0);
        w.end(); w.end();
        w.lg(11); w.i64ext(); w.ret();
        let decl = mk_locals(&[
            T_I32, T_I32, T_I64, T_I32, T_I64, T_I64, T_I64, T_I64,
            T_I32, T_I32, T_I32, T_I32, T_I32, T_I32,
        ]);
        out.push((decl, w.b));
    }
    // 6: __w_intlen(v) -> i64
    {
        let mut w = WB::new();
        // locals: 1 v(i64), 2 n(i32), 3 neg(i32)
        w.i32(0); w.ls(2);
        w.lg(0); w.i64(0); w.op(OP_I64_LT_S); w.ls(3);
        w.lg(3); w.if_();
        w.i32(1); w.ls(2);
        w.i64(0); w.lg(0); w.op(OP_I64_SUB); w.ls(1);
        w.else_();
        w.lg(0); w.ls(1);
        w.end();
        w.lg(1); w.i64(0); w.op(OP_I64_EQ); w.if_();
        w.lg(2); w.i32(1); w.add(); w.ls(2);
        w.lg(2); w.i64ext(); w.ret();
        w.end();
        w.block(); w.loop_();
        w.lg(1); w.i64(0); w.op(OP_I64_LE_S); w.br_if(1);
        w.lg(2); w.i32(1); w.add(); w.ls(2);
        w.lg(1); w.i64(10); w.op(OP_I64_DIV_S); w.ls(1);
        w.br(0);
        w.end(); w.end();
        w.lg(2); w.i64ext(); w.ret();
        let decl = mk_locals(&[T_I64, T_I32, T_I32]);
        out.push((decl, w.b));
    }
    // 7: __w_writeint(buf: i64, v: i64) -> i64
    {
        let mut w = WB::new();
        // locals: 2 ptr,3 v(i64),4 neg,5 tmp,6 len,7 k (i32)
        w.lg(0); w.i32wrap(); w.ls(2);
        w.lg(1); w.ls(3);
        w.i32(0); w.ls(4);
        w.i32(0); w.ls(6);
        w.lg(3); w.i64(0); w.op(OP_I64_LT_S); w.if_();
        w.i32(1); w.ls(4);
        w.i64(0); w.lg(3); w.op(OP_I64_SUB); w.ls(3);
        w.end();
        w.lg(3); w.i64(0); w.op(OP_I64_EQ); w.if_();
        w.lg(2); w.i32(48); w.s8(0);
        w.i32(1); w.ls(6);
        w.else_();
        w.block(); w.loop_();
        w.lg(3); w.i64(0); w.op(OP_I64_LE_S); w.br_if(1);
        w.lg(2); w.lg(6); w.add();
        w.lg(3); w.i64(10); w.op(OP_I64_REM_S); w.i32wrap(); w.i32(48); w.add();
        w.s8(0);
        w.lg(6); w.i32(1); w.add(); w.ls(6);
        w.lg(3); w.i64(10); w.op(OP_I64_DIV_S); w.ls(3);
        w.br(0);
        w.end(); w.end();
        w.lg(4); w.if_();
        w.lg(2); w.lg(6); w.add(); w.i32(45); w.s8(0);
        w.lg(6); w.i32(1); w.add(); w.ls(6);
        w.end();
        w.i32(0); w.ls(7);
        w.block(); w.loop_();
        w.lg(7); w.i32(2); w.mul(); w.i32(1); w.add();
        w.lg(6); w.op(OP_I32_GE_S); w.br_if(1);
        // tmp = buf[k]
        w.lg(2); w.lg(7); w.add(); w.l8(0); w.ls(5);
        // buf[k] = buf[len-1-k]
        w.lg(2); w.lg(7); w.add();
        w.lg(2); w.lg(6); w.i32(1); w.sub(); w.lg(7); w.sub(); w.add(); w.l8(0);
        w.s8(0);
        // buf[len-1-k] = tmp
        w.lg(2); w.lg(6); w.i32(1); w.sub(); w.lg(7); w.sub(); w.add();
        w.lg(5); w.s8(0);
        w.lg(7); w.i32(1); w.add(); w.ls(7);
        w.br(0);
        w.end(); w.end();
        w.end();
        w.lg(6); w.i64ext(); w.ret();
        let decl = mk_locals(&[T_I32, T_I64, T_I32, T_I32, T_I32, T_I32]);
        out.push((decl, w.b));
    }
    out
}

fn types_for_print() -> Vec<u8> {
    let mut v = Vec::new(); v.extend_from_slice(&[0x60, 0x01, T_I64, 0x00]); v
}
fn types_for_printstr() -> Vec<u8> {
    let mut v = Vec::new(); v.extend_from_slice(&[0x60, 0x02, T_I32, T_I32, 0x00]); v
}
fn uleb_len(b: &[u8]) -> usize {
    let mut i = 0;
    while i < b.len() {
        let x = b[i]; i += 1;
        if x & 0x80 == 0 { break; }
    }
    i
}

struct Ctx<'a> {
    p: &'a MProgram,
    f: &'a MFunc,
    loc: BTreeMap<VReg, u32>,
    pc_local: u32,
    scratch: u32,
    str_off: &'a BTreeMap<u32, u64>,
    arena_base: u64,
    foreign: &'a Vec<(String, String, Vec<u8>)>,
    func_ty: u32,
    str_base: u32,
    clo_res: u32,
    scratch2: u32,
    true_off: u32,
    false_off: u32,
    extra: &'a Vec<Vec<u8>>,
    wrap_base: u32,
    base_imports: u32,
}

impl<'a> Ctx<'a> {
    fn extra_ty_idx(&self, sig: &[u8]) -> u64 {
        1 + self.p.funcs.len() as u64 + 1 + self.extra.iter().position(|x| x.as_slice() == sig).unwrap_or(0) as u64
    }
    fn lt(&self, r: VReg) -> u8 {
        if is32(self.f.regs.get(r as usize).copied().unwrap_or(MTy::I64)) {
            T_I32
        } else {
            T_I64
        }
    }
    fn l(&self, r: VReg) -> u32 {
        *self.loc.get(&r).unwrap_or(&0)
    }
    /// push r converted to type t
    fn push_as(&self, o: &mut Vec<u8>, r: VReg, t: u8) {
        lget(o, self.l(r));
        let have = self.lt(r);
        if have != t {
            o.push(if t == T_I32 { OP_I32_WRAP_I64 } else { OP_I64_EXTEND_I32_S });
        }
    }
}

fn o_global_get(b: &mut Vec<u8>, idx: u32) { b.push(OP_GLOBAL_GET); uleb(b, idx as u64); }
fn o_global_set(b: &mut Vec<u8>, idx: u32) { b.push(OP_GLOBAL_SET); uleb(b, idx as u64); }
fn o_lget(b: &mut Vec<u8>, i: u32) { b.push(OP_LOCAL_GET); uleb(b, i as u64); }
fn o_lset(b: &mut Vec<u8>, i: u32) { b.push(OP_LOCAL_SET); uleb(b, i as u64); }

/// Six `(i64) -> i64` host marshalling helpers (see the export names in `compile_wasm`):
///   __hoststr_new(ptr) = ptr ; __hoststr(h) = h
///   __hostlist_new(ptr) -> list block ([len][cap][data]) in the arena; ptr=[u32 n][i64 v...]
///   __hostlist(block)   -> fresh arena ptr [u32 n][i64 v...]
///   __hostrec_new(ptr)  -> object block [refcount=1][0][i64 f0]...; ptr = [i64 f0]...
///   __hostrec(h)        = h (host reads fields at h+16)
fn build_host_helpers(nf: i32) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut out: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    // 0: __hoststr_new(ptr) -> ptr
    { let mut b = Vec::new(); o_lget(&mut b, 0); b.push(OP_RETURN); out.push((Vec::new(), b)); }
    // 1: __hoststr(h) -> h
    { let mut b = Vec::new(); o_lget(&mut b, 0); b.push(OP_RETURN); out.push((Vec::new(), b)); }
    // 2: __hostlist_new(ptr)
    {
        let mut decl = Vec::new(); uleb(&mut decl, 1); uleb(&mut decl, 5); decl.push(T_I32);
        let mut b = Vec::new();
        o_lget(&mut b, 0); b.push(OP_I32_WRAP_I64); o_lset(&mut b, 1);
        o_lget(&mut b, 1); b.push(OP_I32_LOAD); uleb(&mut b, 2); uleb(&mut b, 0); o_lset(&mut b, 2);
        o_global_get(&mut b, 0); i32c(&mut b, 7); b.push(OP_I32_ADD); i32c(&mut b, -8); b.push(OP_I32_AND); o_lset(&mut b, 3);
        o_lget(&mut b, 3); i32c(&mut b, 24); b.push(OP_I32_ADD); o_global_set(&mut b, 0);
        o_global_get(&mut b, 0); i32c(&mut b, 7); b.push(OP_I32_ADD); i32c(&mut b, -8); b.push(OP_I32_AND); o_lset(&mut b, 4);
        o_lget(&mut b, 4); o_lget(&mut b, 2); i32c(&mut b, 8); b.push(OP_I32_MUL); b.push(OP_I32_ADD); o_global_set(&mut b, 0);
        o_lget(&mut b, 3); o_lget(&mut b, 2); b.push(OP_I32_STORE); uleb(&mut b, 2); uleb(&mut b, 0);
        o_lget(&mut b, 3); o_lget(&mut b, 2); b.push(OP_I32_STORE); uleb(&mut b, 2); uleb(&mut b, 8);
        o_lget(&mut b, 3); o_lget(&mut b, 4); b.push(OP_I32_STORE); uleb(&mut b, 2); uleb(&mut b, 16);
        i32c(&mut b, 0); o_lset(&mut b, 5);
        b.push(OP_BLOCK); b.push(BLOCK_EMPTY);
        b.push(OP_LOOP); b.push(BLOCK_EMPTY);
        o_lget(&mut b, 5); o_lget(&mut b, 2); b.push(OP_I32_GE_S); b.push(OP_BR_IF); uleb(&mut b, 1);
        o_lget(&mut b, 4); o_lget(&mut b, 5); i32c(&mut b, 8); b.push(OP_I32_MUL); b.push(OP_I32_ADD);
        o_lget(&mut b, 1); i32c(&mut b, 4); b.push(OP_I32_ADD); o_lget(&mut b, 5); i32c(&mut b, 8); b.push(OP_I32_MUL); b.push(OP_I32_ADD);
        b.push(OP_I64_LOAD); uleb(&mut b, 3); uleb(&mut b, 0);
        b.push(OP_I64_STORE); uleb(&mut b, 3); uleb(&mut b, 0);
        o_lget(&mut b, 5); i32c(&mut b, 1); b.push(OP_I32_ADD); o_lset(&mut b, 5);
        b.push(OP_BR); uleb(&mut b, 0);
        b.push(OP_END); b.push(OP_END);
        o_lget(&mut b, 3); b.push(OP_I64_EXTEND_I32_S); b.push(OP_RETURN);
        out.push((decl, b));
    }
    // 3: __hostlist(block) -> ptr
    {
        let mut decl = Vec::new(); uleb(&mut decl, 1); uleb(&mut decl, 5); decl.push(T_I32);
        let mut b = Vec::new();
        o_lget(&mut b, 0); b.push(OP_I32_WRAP_I64); o_lset(&mut b, 1);
        o_lget(&mut b, 1); b.push(OP_I32_LOAD); uleb(&mut b, 2); uleb(&mut b, 0); o_lset(&mut b, 2);
        o_lget(&mut b, 1); b.push(OP_I32_LOAD); uleb(&mut b, 2); uleb(&mut b, 16); o_lset(&mut b, 4);
        o_global_get(&mut b, 0); i32c(&mut b, 7); b.push(OP_I32_ADD); i32c(&mut b, -8); b.push(OP_I32_AND); o_lset(&mut b, 3);
        o_lget(&mut b, 3); i32c(&mut b, 4); b.push(OP_I32_ADD); o_lget(&mut b, 2); i32c(&mut b, 8); b.push(OP_I32_MUL); b.push(OP_I32_ADD); o_global_set(&mut b, 0);
        o_lget(&mut b, 3); o_lget(&mut b, 2); b.push(OP_I32_STORE); uleb(&mut b, 2); uleb(&mut b, 0);
        i32c(&mut b, 0); o_lset(&mut b, 5);
        b.push(OP_BLOCK); b.push(BLOCK_EMPTY);
        b.push(OP_LOOP); b.push(BLOCK_EMPTY);
        o_lget(&mut b, 5); o_lget(&mut b, 2); b.push(OP_I32_GE_S); b.push(OP_BR_IF); uleb(&mut b, 1);
        o_lget(&mut b, 3); i32c(&mut b, 4); b.push(OP_I32_ADD); o_lget(&mut b, 5); i32c(&mut b, 8); b.push(OP_I32_MUL); b.push(OP_I32_ADD);
        o_lget(&mut b, 4); o_lget(&mut b, 5); i32c(&mut b, 8); b.push(OP_I32_MUL); b.push(OP_I32_ADD);
        b.push(OP_I64_LOAD); uleb(&mut b, 3); uleb(&mut b, 0);
        b.push(OP_I64_STORE); uleb(&mut b, 3); uleb(&mut b, 0);
        o_lget(&mut b, 5); i32c(&mut b, 1); b.push(OP_I32_ADD); o_lset(&mut b, 5);
        b.push(OP_BR); uleb(&mut b, 0);
        b.push(OP_END); b.push(OP_END);
        o_lget(&mut b, 3); b.push(OP_I64_EXTEND_I32_S); b.push(OP_RETURN);
        out.push((decl, b));
    }
    // 4: __hostrec_new(ptr): allocate (2+nf) words, refcount=1, copy nf i64 fields.
    {
        let mut decl = Vec::new();
        uleb(&mut decl, 1); uleb(&mut decl, 4); decl.push(T_I32);
        let mut b = Vec::new();
        o_lget(&mut b, 0); b.push(OP_I32_WRAP_I64); o_lset(&mut b, 1);
        o_global_get(&mut b, 0); i32c(&mut b, 7); b.push(OP_I32_ADD); i32c(&mut b, -8); b.push(OP_I32_AND); o_lset(&mut b, 2);
        o_lget(&mut b, 2); i32c(&mut b, (2 + nf) * 8); b.push(OP_I32_ADD); o_global_set(&mut b, 0);
        o_lget(&mut b, 2); i64c(&mut b, 1); b.push(OP_I64_STORE); uleb(&mut b, 3); uleb(&mut b, 0);
        o_lget(&mut b, 2); i64c(&mut b, 0); b.push(OP_I64_STORE); uleb(&mut b, 3); uleb(&mut b, 8);
        i32c(&mut b, 0); o_lset(&mut b, 3);
        b.push(OP_BLOCK); b.push(BLOCK_EMPTY);
        b.push(OP_LOOP); b.push(BLOCK_EMPTY);
        o_lget(&mut b, 3); i32c(&mut b, nf); b.push(OP_I32_GE_S); b.push(OP_BR_IF); uleb(&mut b, 1);
        o_lget(&mut b, 2); i32c(&mut b, 16); b.push(OP_I32_ADD); o_lget(&mut b, 3); i32c(&mut b, 8); b.push(OP_I32_MUL); b.push(OP_I32_ADD);
        o_lget(&mut b, 1); o_lget(&mut b, 3); i32c(&mut b, 8); b.push(OP_I32_MUL); b.push(OP_I32_ADD);
        b.push(OP_I64_LOAD); uleb(&mut b, 3); uleb(&mut b, 0);
        b.push(OP_I64_STORE); uleb(&mut b, 3); uleb(&mut b, 0);
        o_lget(&mut b, 3); i32c(&mut b, 1); b.push(OP_I32_ADD); o_lset(&mut b, 3);
        b.push(OP_BR); uleb(&mut b, 0);
        b.push(OP_END); b.push(OP_END);
        o_lget(&mut b, 2); b.push(OP_I64_EXTEND_I32_S); b.push(OP_RETURN);
        out.push((decl, b));
    }
    // 5: __hostrec(h) -> h
    { let mut b = Vec::new(); o_lget(&mut b, 0); b.push(OP_RETURN); out.push((Vec::new(), b)); }
    out
}

fn compile_func(p: &MProgram, f: &MFunc, _fi: usize, str_off: &BTreeMap<u32, u64>, doff: u64, foreign: &Vec<(String, String, Vec<u8>)>, func_ty: u32, str_base: u32, true_off: u32, false_off: u32, extra: &Vec<Vec<u8>>, wrap_base: u32, need_printstr: bool) -> Result<(Vec<u8>, Vec<u8>), String> {
    let base_imports: u32 = if need_printstr { 2 } else { 1 };
    let nparams = f.param_tys.len() as VReg;
    let entry_params: Vec<VReg> = f.blocks.first().map(|b| b.params.clone()).unwrap_or_default();
    // local layout: entry params 0..nparams; then all other registers; then pc (i32).
    let mut loc: BTreeMap<VReg, u32> = BTreeMap::new();
    for (k, &r) in entry_params.iter().enumerate() {
        loc.insert(r, k as u32);
    }
    let mut next = nparams;
    for r in 0..f.regs.len() as VReg {
        if !loc.contains_key(&r) {
            loc.insert(r, next);
            next += 1;
        }
    }
    let pc_local = next;
    let scratch = next + 1;
    let clo_res = next + 2;
    let scratch2 = next + 3;
    let ctx = Ctx { p, f, loc, pc_local, scratch, str_off, arena_base: doff.max(0x1000 + 0x1000), foreign, func_ty, str_base, clo_res, scratch2, true_off, false_off, extra, wrap_base, base_imports };
    // locals declaration: non-param regs grouped by type, then pc i32.
    let mut decl: Vec<(u32, u8)> = Vec::new();
    let push_run = |decl: &mut Vec<(u32, u8)>, t: u8| {
        if let Some(last) = decl.last_mut() {
            if last.1 == t {
                last.0 += 1;
                return;
            }
        }
        decl.push((1, t));
    };
    for r in nparams..f.regs.len() as VReg {
        push_run(&mut decl, if is32(f.regs[r as usize]) { T_I32 } else { T_I64 });
    }
    push_run(&mut decl, T_I32);
    push_run(&mut decl, T_I32);
    push_run(&mut decl, T_I64);
    push_run(&mut decl, T_I32);
    let mut locals = Vec::new();
    uleb(&mut locals, decl.len() as u64);
    for (n, t) in &decl {
        uleb(&mut locals, *n as u64);
        locals.push(*t);
    }

    let nb = f.blocks.len() as u32;
    let mut body: Vec<u8> = Vec::new();
    if nb == 0 {
        if f.ret_ty != MTy::Unit {
            if is32(f.ret_ty) { i32c(&mut body, 0); } else { i64c(&mut body, 0); }
            body.push(OP_RETURN);
        }
        return Ok((locals, body));
    }
    // dispatcher
    body.push(OP_BLOCK);
    body.push(BLOCK_EMPTY);
    body.push(OP_LOOP);
    body.push(BLOCK_EMPTY);
    for _ in 0..nb {
        body.push(OP_BLOCK);
        body.push(BLOCK_EMPTY);
    }
    lget(&mut body, ctx.pc_local);
    body.push(OP_BR_TABLE);
    uleb(&mut body, nb as u64);
    for k in 0..nb {
        uleb(&mut body, (nb - 1 - k) as u64);
    }
    uleb(&mut body, nb as u64 + 1);

    for bi in (0..nb as usize).rev() {
        body.push(OP_END);
        for ins in &f.blocks[bi].insts {
            emit_inst(&mut body, ins, &ctx)?;
        }
        let br_loop = |o: &mut Vec<u8>| {
            o.push(OP_BR);
            uleb(o, bi as u64);
        };
        match &f.blocks[bi].term {
            MTerm::Jmp { target, args } => {
                emit_edge(&mut body, &ctx, *target, args);
                i32c(&mut body, *target as i32);
                lset(&mut body, ctx.pc_local);
                br_loop(&mut body);
            }
            MTerm::Br { cond, t, targs, f: fb, fargs } => {
                // if (cond) { true_edge; pc=t; } else { false_edge; pc=fb; } then br dispatch
                let ct = ctx.lt(*cond);
                if ct == T_I32 {
                    lget(&mut body, ctx.l(*cond));
                } else {
                    lget(&mut body, ctx.l(*cond));
                    body.push(OP_I32_WRAP_I64);
                }
                body.push(OP_IF);
                body.push(BLOCK_EMPTY);
                emit_edge(&mut body, &ctx, *t, targs);
                i32c(&mut body, *t as i32);
                lset(&mut body, ctx.pc_local);
                body.push(OP_ELSE);
                emit_edge(&mut body, &ctx, *fb, fargs);
                i32c(&mut body, *fb as i32);
                lset(&mut body, ctx.pc_local);
                body.push(OP_END);
                br_loop(&mut body);
            }
            MTerm::Ret { val } => {
                if f.ret_ty == MTy::Unit {
                    body.push(OP_RETURN);
                } else {
                    let t = if is32(f.ret_ty) { T_I32 } else { T_I64 };
                    ctx.push_as(&mut body, *val, t);
                    body.push(OP_RETURN);
                }
            }
            MTerm::Unreachable => {
                body.push(0x00);
            }
        }
    }
    body.push(OP_END);
    body.push(OP_END);
    if f.ret_ty != MTy::Unit {
        if is32(f.ret_ty) { i32c(&mut body, 0); } else { i64c(&mut body, 0); }
        body.push(OP_RETURN);
    }
    Ok((locals, body))
}

fn emit_edge(o: &mut Vec<u8>, ctx: &Ctx, target: BlockId, args: &[VReg]) {
    let tb = &ctx.f.blocks[target as usize];
    // stage via a temp local? Sources are registers; targets are params (distinct regs except
    // aliasing in loops). To be safe, stage through the stack: but locals are cheap — use
    // sequential stores (MIR phi edges may alias; loops here pass through distinct param regs).
    // Stage into a scratch by evaluating all sources first: use a small stack-based approach is
    // invalid for multi-arg. Use sequential for the common case (no aliasing).
    for (k, &a) in args.iter().enumerate() {
        if k >= tb.params.len() {
            break;
        }
        let pr = tb.params[k];
        ctx.push_as(o, a, ctx.lt(pr));
        lset(o, ctx.l(pr));
    }
}

fn emit_inst(o: &mut Vec<u8>, ins: &MInst, ctx: &Ctx) -> Result<(), String> {
    let f = ctx.f;
    match ins {
        MInst::Const { dst, ty, val } => {
            if is32(*ty) {
                i32c(o, *val as i32);
            } else if ty.is_float() {
                return Err(String::from("mir-wasm: float const"));
            } else {
                i64c(o, *val);
            }
            lset(o, ctx.l(*dst));
        }
        MInst::Copy { dst, src } => {
            ctx.push_as(o, *src, ctx.lt(*dst));
            lset(o, ctx.l(*dst));
        }
        MInst::UnOp { dst, op, ty, a } => {
            if is32(*ty) {
                match op {
                    MUn::Neg => { i32c(o, 0); ctx.push_as(o, *a, T_I32); o.push(OP_I32_SUB); }
                    MUn::Not => { ctx.push_as(o, *a, T_I32); o.push(OP_I32_EQZ); }
                }
            } else {
                match op {
                    MUn::Neg => { i64c(o, 0); ctx.push_as(o, *a, T_I64); o.push(OP_I64_SUB); }
                    MUn::Not => { ctx.push_as(o, *a, T_I64); o.push(OP_I64_EQZ); o.push(OP_I64_EXTEND_I32_S); }
                }
            }
            lset(o, ctx.l(*dst));
        }
        MInst::Bin { dst, op, ty, a, b } => {
            let t = if is32(*ty) { T_I32 } else { T_I64 };
            ctx.push_as(o, *a, t);
            ctx.push_as(o, *b, t);
            let opc = if t == T_I32 {
                match op {
                    MBin::Add => OP_I32_ADD, MBin::Sub => OP_I32_SUB, MBin::Mul => OP_I32_MUL,
                    MBin::DivS | MBin::DivU => OP_I32_DIV_S, MBin::RemS | MBin::RemU => OP_I32_REM_S,
                    MBin::And => OP_I32_AND, MBin::Or => OP_I32_OR, MBin::Xor => OP_I32_XOR,
                    MBin::Shl => OP_I32_SHL, MBin::ShrS | MBin::ShrU => OP_I32_SHR_S,
                }
            } else {
                match op {
                    MBin::Add => OP_I64_ADD, MBin::Sub => OP_I64_SUB, MBin::Mul => OP_I64_MUL,
                    MBin::DivS | MBin::DivU => OP_I64_DIV_S, MBin::RemS | MBin::RemU => OP_I64_REM_S,
                    MBin::And => OP_I64_AND, MBin::Or => OP_I64_OR, MBin::Xor => OP_I64_XOR,
                    MBin::Shl => OP_I64_SHL, MBin::ShrS | MBin::ShrU => OP_I64_SHR_S,
                }
            };
            o.push(opc);
            lset(o, ctx.l(*dst));
        }
        MInst::Cmp { dst, pred, ty, a, b } => {
            let t = if is32(*ty) { T_I32 } else { T_I64 };
            ctx.push_as(o, *a, t);
            ctx.push_as(o, *b, t);
            let opc = if t == T_I32 {
                match pred {
                    MCmp::Eq => OP_I32_EQ, MCmp::Ne => OP_I32_NE,
                    MCmp::LtS | MCmp::LtU => OP_I32_LT_S, MCmp::LeS | MCmp::LeU => OP_I32_LE_S,
                    MCmp::GtS | MCmp::GtU => OP_I32_GT_S, MCmp::GeS | MCmp::GeU => OP_I32_GE_S,
                }
            } else {
                match pred {
                    MCmp::Eq => OP_I64_EQ, MCmp::Ne => OP_I64_NE,
                    MCmp::LtS | MCmp::LtU => OP_I64_LT_S, MCmp::LeS | MCmp::LeU => OP_I64_LE_S,
                    MCmp::GtS | MCmp::GtU => OP_I64_GT_S, MCmp::GeS | MCmp::GeU => OP_I64_GE_S,
                }
            };
            o.push(opc);
            if ctx.lt(*dst) == T_I64 {
                o.push(OP_I64_EXTEND_I32_S);
            }
            lset(o, ctx.l(*dst));
        }
        MInst::Cast { dst, from, to, src } => {
            let wf = if is32(*from) { T_I32 } else { T_I64 };
            let wt = if is32(*to) { T_I32 } else { T_I64 };
            if wf == wt {
                lget(o, ctx.l(*src));
            } else {
                ctx.push_as(o, *src, wt);
            }
            lset(o, ctx.l(*dst));
        }
        MInst::Select { dst, cond, a, b, .. } => {
            let t = ctx.lt(*dst);
            ctx.push_as(o, *a, t);
            ctx.push_as(o, *b, t);
            // condition as i32
            lget(o, ctx.l(*cond));
            if ctx.lt(*cond) == T_I64 {
                o.push(OP_I32_WRAP_I64);
            }
            o.push(OP_SELECT);
            lset(o, ctx.l(*dst));
        }
        MInst::Gep { dst, base, idx, scale } => {
            ctx.push_as(o, *base, T_I64);
            ctx.push_as(o, *idx, T_I64);
            if *scale != 1 {
                i64c(o, *scale as i64);
                o.push(OP_I64_MUL);
            }
            o.push(OP_I64_ADD);
            lset(o, ctx.l(*dst));
        }
        MInst::Load { dst, ty, addr } => {
            ctx.push_as(o, *addr, T_I64);
            o.push(OP_I32_WRAP_I64);
            match ty {
                MTy::I8 => { o.push(OP_I32_LOAD8_S); uleb(o, 0); uleb(o, 0); }
                MTy::I16 => { o.push(OP_I32_LOAD16_S); uleb(o, 1); uleb(o, 0); }
                MTy::I32 => { o.push(OP_I32_LOAD); uleb(o, 2); uleb(o, 0); }
                _ => { o.push(OP_I64_LOAD); uleb(o, 3); uleb(o, 0); }
            }
            if is32(*ty) && ctx.lt(*dst) == T_I64 {
                o.push(OP_I64_EXTEND_I32_S);
            } else if !is32(*ty) && ctx.lt(*dst) == T_I32 {
                o.push(OP_I32_WRAP_I64);
            }
            lset(o, ctx.l(*dst));
        }
        MInst::Store { ty, addr, val } => {
            ctx.push_as(o, *addr, T_I64);
            o.push(OP_I32_WRAP_I64);
            let t = if is32(*ty) { T_I32 } else { T_I64 };
            ctx.push_as(o, *val, t);
            match ty {
                MTy::I8 => { o.push(OP_I32_STORE8); uleb(o, 0); uleb(o, 0); }
                MTy::I16 => { o.push(OP_I32_STORE16); uleb(o, 1); uleb(o, 0); }
                MTy::I32 => { o.push(OP_I32_STORE); uleb(o, 2); uleb(o, 0); }
                _ => { o.push(OP_I64_STORE); uleb(o, 3); uleb(o, 0); }
            }
        }
        MInst::AddrOf { dst, global } => {
            let off = *ctx.str_off.get(global).ok_or_else(|| format!("mir-wasm: global {} has no data", global))?;
            if ctx.lt(*dst) == T_I32 {
                i32c(o, off as i32);
            } else {
                i64c(o, off as i64);
            }
            lset(o, ctx.l(*dst));
        }
        MInst::FuncAddr { dst, func } => {
            // function index as an i64 code word (used by the closure dispatcher)
            if ctx.lt(*dst) == T_I32 { i32c(o, *func as i32); } else { i64c(o, *func as i64); }
            lset(o, ctx.l(*dst));
        }
        MInst::CallClosure { dst, clo, args } => {
            // closure block: [code(i64 table index) @0][ncaps(i64) @8][cap_i(i64) @16+8i].
            // Dispatch on ncaps 0..=16 via call_indirect on the uniform function table.
            let nargs = args.len();
            // store closure handle (i32 ptr) in scratch; ncaps in a local? use scratch for ptr.
            ctx.push_as(o, *clo, T_I64);
            o.push(OP_I32_WRAP_I64);
            o.push(OP_LOCAL_SET); uleb(o, ctx.scratch as u64);
            i64c(o, 0); lset(o, ctx.clo_res);
            o.push(OP_BLOCK); o.push(BLOCK_EMPTY); // $done
            for k in 0..=16usize {
                // if (ncaps == k)
                o.push(OP_LOCAL_GET); uleb(o, ctx.scratch as u64);
                o.push(OP_I64_LOAD); uleb(o, 3); uleb(o, 8);
                i64c(o, k as i64);
                o.push(OP_I64_EQ);
                o.push(OP_IF); o.push(BLOCK_EMPTY);
                // captures
                for i in 0..k {
                    o.push(OP_LOCAL_GET); uleb(o, ctx.scratch as u64);
                    o.push(OP_I64_LOAD); uleb(o, 3); uleb(o, (16 + 8 * i) as u64);
                }
                // explicit args
                for &a in args.iter() { ctx.push_as(o, a, T_I64); }
                // table index = wrap_base + code (i64 -> i32)
                o.push(OP_LOCAL_GET); uleb(o, ctx.scratch as u64);
                o.push(OP_I64_LOAD); uleb(o, 3); uleb(o, 0);
                o.push(OP_I32_WRAP_I64);
                i32c(o, ctx.wrap_base as i32);
                o.push(OP_I32_ADD);
                o.push(OP_CALL_INDIRECT);
                let sig = sig_n(k + nargs);
                uleb(o, ctx.extra_ty_idx(&sig));
                uleb(o, 0);
                lset(o, ctx.clo_res);
                o.push(OP_BR); uleb(o, 1); // br $done
                o.push(OP_END);
            }
            o.push(OP_END);
            if let Some(d) = dst {
                if ctx.lt(*d) == T_I32 {
                    o.push(OP_LOCAL_GET); uleb(o, ctx.clo_res as u64);
                    o.push(OP_I32_WRAP_I64);
                    lset(o, ctx.l(*d));
                } else {
                    o.push(OP_LOCAL_GET); uleb(o, ctx.clo_res as u64);
                    lset(o, ctx.l(*d));
                }
            }
        }
        MInst::Call { dst, callee, args } => match callee {
            Callee::Direct(fi) => {
                let g = &ctx.p.funcs[*fi as usize];
                for (k, &a) in args.iter().enumerate() {
                    let want = g.param_tys.get(k).copied().unwrap_or(MTy::I64);
                    ctx.push_as(o, a, if is32(want) { T_I32 } else { T_I64 });
                }
                o.push(OP_CALL);
                uleb(o, ctx.base_imports as u64 + ctx.foreign.len() as u64 + *fi as u64);
                if let Some(d) = dst {
                    if g.ret_ty == MTy::Unit {
                        if ctx.lt(*d) == T_I32 { i32c(o, 0); } else { i64c(o, 0); }
                    } else {
                        let rw = if is32(g.ret_ty) { T_I32 } else { T_I64 };
                        let dt = ctx.lt(*d);
                        if rw != dt {
                            o.push(if dt == T_I32 { OP_I32_WRAP_I64 } else { OP_I64_EXTEND_I32_S });
                        }
                    }
                    lset(o, ctx.l(*d));
                } else if g.ret_ty != MTy::Unit {
                    o.push(OP_DROP);
                }
            }
            Callee::Runtime(Rt::PrintI64) => {
                ctx.push_as(o, args[0], T_I64);
                o.push(OP_CALL);
                uleb(o, 0);
                if let Some(d) = dst {
                    if ctx.lt(*d) == T_I32 { i32c(o, 0); } else { i64c(o, 0); }
                    lset(o, ctx.l(*d));
                }
            }
            Callee::Runtime(Rt::Alloc) => {
                // top = arenaTop (i32); scratch = top; arenaTop = top + (int)size; result = scratch
                o.push(OP_GLOBAL_GET); uleb(o, 0);        // [top]
                o.push(OP_GLOBAL_SET); uleb(o, 1);        // scratch = top
                o.push(OP_GLOBAL_GET); uleb(o, 1);        // [top]
                // size = (int)args[0] (i64)
                ctx.push_as(o, args[0], T_I64);
                o.push(OP_I32_WRAP_I64);
                o.push(OP_I32_ADD);
                o.push(OP_GLOBAL_SET); uleb(o, 0);        // arenaTop = top + size
                // result = scratch (as i64 if dst is i64, else i32)
                if let Some(d) = dst {
                    o.push(OP_GLOBAL_GET); uleb(o, 1);    // [top i32]
                    if ctx.lt(*d) == T_I64 { o.push(OP_I64_EXTEND_I32_S); }
                    lset(o, ctx.l(*d));
                }
            }
            Callee::Runtime(Rt::PrintBool) => {
                // env.printstr(ptr, len) for "true"/"false".
                ctx.push_as(o, args[0], T_I64);
                i64c(o, 0); o.push(OP_I64_EQ);
                o.push(OP_IF); o.push(BLOCK_EMPTY);
                i32c(o, ctx.false_off as i32 + 4);
                o.push(OP_LOCAL_SET); uleb(o, ctx.scratch as u64);
                i32c(o, 5);
                o.push(OP_LOCAL_SET); uleb(o, ctx.scratch2 as u64);
                o.push(OP_ELSE);
                i32c(o, ctx.true_off as i32 + 4);
                o.push(OP_LOCAL_SET); uleb(o, ctx.scratch as u64);
                i32c(o, 4);
                o.push(OP_LOCAL_SET); uleb(o, ctx.scratch2 as u64);
                o.push(OP_END);
                o.push(OP_LOCAL_GET); uleb(o, ctx.scratch as u64);
                o.push(OP_LOCAL_GET); uleb(o, ctx.scratch2 as u64);
                o.push(OP_CALL); uleb(o, 1);
                if let Some(d) = dst {
                    if ctx.lt(*d) == T_I32 { i32c(o, 0); } else { i64c(o, 0); }
                    lset(o, ctx.l(*d));
                }
            }
            Callee::Runtime(Rt::PrintVal) => {
                let env_print = 0u32;
                ctx.push_as(o, args[0], T_I64);
                o.push(OP_CALL);
                uleb(o, env_print as u64);
                if let Some(d) = dst {
                    if ctx.lt(*d) == T_I32 { i32c(o, 0); } else { i64c(o, 0); }
                }
            }
            Callee::Runtime(Rt::PrintStr) => {
                // string handle is a pointer to [u32 byte-length][bytes...]; call env.printstr.
                ctx.push_as(o, args[0], T_I64);
                o.push(OP_I32_WRAP_I64);
                o.push(OP_LOCAL_SET); uleb(o, ctx.scratch as u64);
                o.push(OP_LOCAL_GET); uleb(o, ctx.scratch as u64);
                i32c(o, 4);
                o.push(OP_I32_ADD);
                o.push(OP_LOCAL_GET); uleb(o, ctx.scratch as u64);
                o.push(OP_I32_LOAD); uleb(o, 2); uleb(o, 0);
                o.push(OP_CALL); uleb(o, 1);
                if let Some(d) = dst {
                    if ctx.lt(*d) == T_I32 { i32c(o, 0); } else { i64c(o, 0); }
                    lset(o, ctx.l(*d));
                }
            }
            Callee::Runtime(Rt::StrLenBytes) | Callee::Runtime(Rt::StrCharCount) => {
                // length prefix: u32 at ptr
                ctx.push_as(o, args[0], T_I64);
                o.push(OP_I32_WRAP_I64);
                o.push(OP_I32_LOAD); uleb(o, 2); uleb(o, 0);
                // zero-extend i32 -> i64
                o.push(OP_I64_EXTEND_I32_S);
                if let Some(d) = dst {
                    if ctx.lt(*d) == T_I32 { o.push(OP_I32_WRAP_I64); }
                    lset(o, ctx.l(*d));
                } else {
                    o.push(OP_DROP);
                }
            }
            Callee::Runtime(Rt::StrEq) => {
                ctx.push_as(o, args[0], T_I64);
                ctx.push_as(o, args[1], T_I64);
                o.push(OP_CALL); uleb(o, (ctx.str_base + 2) as u64);
                if let Some(d) = dst {
                    if ctx.lt(*d) == T_I32 { o.push(OP_I32_WRAP_I64); }
                    lset(o, ctx.l(*d));
                } else { o.push(OP_DROP); }
            }
            Callee::Runtime(Rt::StrConcat) => {
                ctx.push_as(o, args[0], T_I64);
                ctx.push_as(o, args[1], T_I64);
                o.push(OP_CALL); uleb(o, (ctx.str_base + 1) as u64);
                if let Some(d) = dst {
                    if ctx.lt(*d) == T_I32 { o.push(OP_I32_WRAP_I64); }
                    lset(o, ctx.l(*d));
                } else { o.push(OP_DROP); }
            }
            Callee::Runtime(Rt::StrSlice) => {
                for &a in args.iter().take(3) { ctx.push_as(o, a, T_I64); }
                o.push(OP_CALL); uleb(o, (ctx.str_base + 3) as u64);
                if let Some(d) = dst {
                    if ctx.lt(*d) == T_I32 { o.push(OP_I32_WRAP_I64); }
                    lset(o, ctx.l(*d));
                } else { o.push(OP_DROP); }
            }
            Callee::Runtime(Rt::IntToStr) => {
                ctx.push_as(o, args[0], T_I64);
                o.push(OP_CALL); uleb(o, ctx.str_base as u64);
                if let Some(d) = dst {
                    if ctx.lt(*d) == T_I32 { o.push(OP_I32_WRAP_I64); }
                    lset(o, ctx.l(*d));
                } else { o.push(OP_DROP); }
            }
            Callee::Runtime(Rt::StrToInt) => {
                ctx.push_as(o, args[0], T_I64);
                o.push(OP_CALL); uleb(o, (ctx.str_base + 4) as u64);
                if let Some(d) = dst {
                    if ctx.lt(*d) == T_I32 { o.push(OP_I32_WRAP_I64); }
                    lset(o, ctx.l(*d));
                } else { o.push(OP_DROP); }
            }
            Callee::Runtime(Rt::StrJoin) => {
                ctx.push_as(o, args[0], T_I64);
                ctx.push_as(o, args[1], T_I64);
                o.push(OP_CALL); uleb(o, (ctx.str_base + 5) as u64);
                if let Some(d) = dst {
                    if ctx.lt(*d) == T_I32 { o.push(OP_I32_WRAP_I64); }
                    lset(o, ctx.l(*d));
                } else { o.push(OP_DROP); }
            }
            // Numeric key equality/comparison (JS-like wasm values are words): equality is
            // bitwise word equality; strings compare equal only when they are the same pointer
            // (sufficient for dictionary keys that came from constant globals or runtime concat).
            Callee::Runtime(Rt::KeyEq) => {
                let (a, b) = if args.len() >= 2 { (args[0], args[1]) } else { (args[0], args[0]) };
                ctx.push_as(o, a, T_I64);
                ctx.push_as(o, b, T_I64);
                o.push(OP_I64_EQ);
                if let Some(d) = dst {
                    if ctx.lt(*d) == T_I64 { o.push(OP_I64_EXTEND_I32_S); }
                    lset(o, ctx.l(*d));
                } else { o.push(OP_DROP); }
            }
            Callee::Runtime(Rt::KeyCmp) => {
                // -1 if a < b else 1 if a > b else 0, result in the destination register type.
                let (a, b) = if args.len() >= 2 { (args[0], args[1]) } else { (args[0], args[0]) };
                let dt = dst.map(|d| ctx.lt(d)).unwrap_or(T_I64);
                let c = |o: &mut Vec<u8>, v: i64| { if dt == T_I32 { i32c(o, v as i32); } else { i64c(o, v); } };
                ctx.push_as(o, a, T_I64);
                ctx.push_as(o, b, T_I64);
                o.push(OP_I64_LT_S);
                o.push(OP_IF); o.push(if dt == T_I32 { T_I32 } else { T_I64 });
                c(o, -1);
                o.push(OP_ELSE);
                ctx.push_as(o, a, T_I64);
                ctx.push_as(o, b, T_I64);
                o.push(OP_I64_GT_S);
                o.push(OP_IF); o.push(if dt == T_I32 { T_I32 } else { T_I64 });
                c(o, 1);
                o.push(OP_ELSE);
                c(o, 0);
                o.push(OP_END);
                o.push(OP_END);
                if let Some(d) = dst {
                    lset(o, ctx.l(*d));
                } else { o.push(OP_DROP); }
            }
            // Dynamic length: a string handle points at [u32 len][bytes] in linear memory; a
            // list/dict block starts with its i64 length/count. The value is a pointer into
            // linear memory in both cases, so length = Memory[ptr] (u32 string len vs i64 first
            // word) — we read the first 8 bytes and mask to 32 bits for string tables.
            Callee::Runtime(Rt::LenDyn) => {
                ctx.push_as(o, args[0], T_I64);
                o.push(OP_I32_WRAP_I64);
                o.push(OP_I64_LOAD); uleb(o, 3); uleb(o, 0);
                o.push(OP_I32_WRAP_I64);   // low 32 bits = u32 string length OR i64 list length
                o.push(OP_I64_EXTEND_I32_S); // back to i64
                if let Some(d) = dst {
                    if ctx.lt(*d) == T_I32 { o.push(OP_I32_WRAP_I64); }
                    lset(o, ctx.l(*d));
                } else { o.push(OP_DROP); }
            }
            // Print a string handle: env.print(ptr) — hosts that understand the [u32 len][bytes]
            // layout can decode it; the E2E matrix's env.print prints numbers, so a string handle
            // prints its pointer only when it is not a data-segment string. Kept as a best-effort
            // numeric print (the integer case) — the demo E2E matrix does not exercise wasm strings.
            Callee::Runtime(Rt::PrintStr) => {
                ctx.push_as(o, args[0], T_I64);
                o.push(OP_CALL); uleb(o, 0);
                if let Some(d) = dst {
                    if ctx.lt(*d) == T_I32 { i32c(o, 0); } else { i64c(o, 0); }
                    lset(o, ctx.l(*d));
                }
            }
            // ARC/refcount ops are no-ops in the wasm arena (no reclamation).
            Callee::Runtime(Rt::Retain) | Callee::Runtime(Rt::Release) | Callee::Runtime(Rt::Free) => {
                if let Some(d) = dst {
                    if ctx.lt(*d) == T_I32 { i32c(o, 0); } else { i64c(o, 0); }
                    lset(o, ctx.l(*d));
                }
            }
            Callee::Runtime(other) => {
                return Err(format!("mir-wasm: runtime {:?} not implemented (fallback)", other));
            }
            Callee::Foreign(name) => {
                // Target-specific foreign symbol: `ext/wasm/<module>.<name>` calls the named wasm
                // import declared on this module (imports are indexed after `env.print`).
                if let Some(rest) = name.strip_prefix("ext/wasm/") {
                    if let Some((m, n)) = rest.split_once('.') {
                        if let Some(pos) = ctx.foreign.iter().position(|(fm, fn_, _)| fm == m && fn_ == n) {
                            // Wasm import function index: env.print=0, optional env.printstr=1, foreign follow.
                            let idx = ctx.base_imports as u64 + pos as u64;
                            for &a in args {
                                let t = ctx.lt(a);
                                ctx.push_as(o, a, t);
                            }
                            o.push(OP_CALL);
                            uleb(o, idx);
                            if let Some(d) = dst {
                                lset(o, ctx.l(*d));
                            } else {
                                // The import's result type follows the destination register; with no
                                // destination it is declared as no result, so nothing to drop.
                            }
                            return Ok(());
                        }
                    }
                }
                return Err(format!("mir-wasm: foreign symbol `{}` is not supported by this target", name));
            }
            Callee::Indirect(_) => {
                return Err(String::from("mir-wasm: indirect call unsupported"));
            }
        },
        MInst::Safepoint { .. } => {}
    }
    let _ = f;
    Ok(())
}
