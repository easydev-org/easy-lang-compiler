//! A small **runtime library written in MIR** (rtlib).
//!
//! Rather than each target backend hand-implementing every collection operation, the lowering
//! links these MIR functions into the program when a program uses a runtime op that can be
//! expressed with the base MIR subset (`Alloc`, `Load`, `Store`, `Gep`, `Bin`, `Cmp`, `Br`, `Call`).
//! Every backend that supports the base subset automatically gets lists and dicts — the runtime
//! is target-independent by construction.
//!
//! Layouts (all i64 words, little-endian, zero-initialised by `Rt::Alloc`):
//!   * list: 24-byte header `[len @0][cap @8][data_ptr @16]`; `data` is `cap` i64 words.
//!   * dict: 16-byte header `[count @0][entries_ptr @8]`; entries are `count` pairs `[k, v]`
//!     stored linearly (linear scan; small maps).

use crate::ir::*;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

pub const LIST_NEW: &str = "__rt_list_new";
pub const LIST_PUSH: &str = "__rt_list_push";
pub const LIST_GET: &str = "__rt_list_get";
pub const LIST_SET: &str = "__rt_list_set";
pub const LIST_LEN: &str = "__rt_list_len";
pub const LIST_CONCAT: &str = "__rt_list_concat";
pub const LIST_SLICE: &str = "__rt_list_slice";
pub const DICT_NEW: &str = "__rt_dict_new";
pub const DICT_SET: &str = "__rt_dict_set";
pub const DICT_GET: &str = "__rt_dict_get";
pub const DICT_GET_OR: &str = "__rt_dict_get_or";
pub const DICT_REMOVE: &str = "__rt_dict_remove";
pub const DICT_LEN: &str = "__rt_dict_len";
pub const AGG_SET: &str = "__rt_agg_set";
pub const LIST_SUM: &str = "__rt_list_sum";
pub const LIST_REVERSED: &str = "__rt_list_reversed";
pub const LIST_SORTED: &str = "__rt_list_sorted";
pub const LIST_CONTAINS: &str = "__rt_list_contains";
pub const LIST_INDEXOF: &str = "__rt_list_indexof";
pub const LIST_LASTINDEX: &str = "__rt_list_lastindex";
pub const LIST_RANGE: &str = "__rt_list_range";
pub const LIST_ENUMERATE: &str = "__rt_list_enumerate";
pub const POW: &str = "__rt_pow";
pub const LIST_ZIP: &str = "__rt_list_zip";
pub const COLL_COPY: &str = "__rt_coll_copy";
pub const DICT_SET_DEFAULT: &str = "__rt_dict_set_default";
pub const DICT_POP: &str = "__rt_dict_pop";
pub const DICT_MERGE: &str = "__rt_dict_merge";
pub const LIST_POP: &str = "__rt_list_pop";
pub const LIST_DISTINCT: &str = "__rt_list_distinct";
pub const LIST_SET_ADD: &str = "__rt_list_set_add";
pub const LIST_SET_UNION: &str = "__rt_list_set_union";
pub const LIST_SET_INTER: &str = "__rt_list_set_inter";
pub const LIST_SET_DIFF: &str = "__rt_list_set_diff";
pub const LIST_COUNT: &str = "__rt_list_count";
pub const LIST_ANY: &str = "__rt_list_any";
pub const LIST_ALL: &str = "__rt_list_all";
pub const LIST_MIN: &str = "__rt_list_min";
pub const LIST_MAX: &str = "__rt_list_max";
pub const RES_NEW: &str = "__rt_res_new";
pub const DICT_KEYS: &str = "__rt_dict_keys";
pub const DICT_VALUES: &str = "__rt_dict_values";

/// Stable **foreign symbol** names (open extension point, never encoded in the IR enums).
/// `std/…` = portable semantics with a default MIR rtlib implementation; `opt/<target>/…` =
/// optional target-specific implementation hint (semantically equivalent to a `std/…` op);
/// `ext/<target>/…` = target-specific capability only that target can implement.
pub const SYM_LIST_SUM: &str = "std/list/sum";

/// Map a foreign symbol name to the runtime op that implements its portable semantics (used by
/// the MIR interpreter and as the default resolution target for backends). `None` for unknown or
/// target-specific (`ext/…`) symbols.
pub fn foreign_to_rt(name: &str) -> Option<Rt> {
    Some(match name {
        SYM_LIST_SUM => Rt::ListSum,
        _ => return None,
    })
}

/// Rewrite `Callee::Foreign(name)` calls whose portable semantics is known into
/// `Callee::Runtime(rt)` (so every backend's existing runtime lowering handles them). Symbols in
/// `skip` are left as `Foreign` for a backend that overrides them (e.g. CLR's LINQ).
pub fn resolve_foreign_default(p: &mut MProgram, skip: &[&str]) {
    for f in &mut p.funcs {
        for b in &mut f.blocks {
            for i in &mut b.insts {
                if let MInst::Call { callee, .. } = i {
                    if let Callee::Foreign(name) = callee {
                        if skip.iter().any(|s| s == name) { continue; }
                        if let Some(rt) = foreign_to_rt(name) {
                            *callee = Callee::Runtime(rt);
                        }
                    }
                }
            }
        }
    }
}

/// Names of foreign symbols still unresolved in the program (each would be an extension symbol
/// only a specific target could implement, or a typo), excluding symbols the calling target
/// implements itself (`handled`).
/// Names of foreign symbols still unresolved, ignoring symbols a backend implements itself under
/// its own target namespace `ext/<target>/…`.
pub fn unresolved_foreign_for_target(p: &MProgram, target: &str) -> Vec<String> {
    let prefix = alloc::format!("ext/{}/", target);
    let mut out: Vec<String> = Vec::new();
    for f in &p.funcs {
        for b in &f.blocks {
            for i in &b.insts {
                if let MInst::Call { callee: Callee::Foreign(name), .. } = i {
                    if name.starts_with(&prefix) { continue; }
                    if !out.contains(name) { out.push(name.clone()); }
                }
            }
        }
    }
    out
}

pub fn unresolved_foreign(p: &MProgram) -> Vec<String> {
    unresolved_foreign_except(p, &[])
}

/// Like [`unresolved_foreign`], but symbols in `handled` are implemented directly by the target
/// (e.g. CLR's LINQ override of `std/list/sum`) and are not reported as unresolved.
pub fn unresolved_foreign_except(p: &MProgram, handled: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for f in &p.funcs {
        for b in &f.blocks {
            for i in &b.insts {
                if let MInst::Call { callee: Callee::Foreign(name), .. } = i {
                    if handled.iter().any(|h| h == name) { continue; }
                    if !out.contains(name) { out.push(name.clone()); }
                }
            }
        }
    }
    out
}

/// Build the rtlib functions the program needs, append them to `p.funcs`, and rewrite
/// `Call(Runtime(List*/Dict*))` to `Call(Direct(fid))`.
///
/// The dependency closure is computed as a fixpoint: helper bodies call each other through the
/// runtime ABI (`Rt::ListContains`, `Rt::KeyCmp`, ...), so a helper appended for the user program
/// may pull in more helpers.
pub fn link_rtlib(p: &mut MProgram) {
    let mut used: BTreeMap<&'static str, Rt> = BTreeMap::new();
    let collect = |funcs: &[MFunc], used: &mut BTreeMap<&'static str, Rt>| {
        for f in funcs {
            for b in &f.blocks {
                for i in &b.insts {
                    if let MInst::Call { callee: Callee::Runtime(rt), .. } = i {
                        if let Some(name) = rt_name(*rt) {
                            used.insert(name, *rt);
                        }
                    }
                }
            }
        }
    };
    collect(&p.funcs, &mut used);
    if used.is_empty() {
        return;
    }
    // The list block (ids 0..6) is referenced by relative id from dict and list helpers, so it
    // must be appended first and contiguously whenever any list/dict/collection helper is used.
    let any_rt = |u: &BTreeMap<&'static str, Rt>| -> bool { !u.is_empty() };
    let mut names: BTreeMap<&'static str, FuncId> = BTreeMap::new();
    let base = p.funcs.len() as FuncId;
    let mut appended: Vec<&'static str> = Vec::new();
    // list base block
    for (f, n) in [list_new(), list_push(), list_get(), list_set(), list_len(), list_concat()]
        .into_iter()
        .zip([LIST_NEW, LIST_PUSH, LIST_GET, LIST_SET, LIST_LEN, LIST_CONCAT])
    {
        names.insert(n, p.funcs.len() as FuncId);
        p.funcs.push(f);
        appended.push(n);
    }
    // dict base block
    for (f, n) in [dict_new(), dict_set(), dict_get(), dict_get_or(), dict_remove(), dict_len()]
        .into_iter()
        .zip([DICT_NEW, DICT_SET, DICT_GET, DICT_GET_OR, DICT_REMOVE, DICT_LEN])
    {
        names.insert(n, p.funcs.len() as FuncId);
        p.funcs.push(f);
        appended.push(n);
    }
    let extra: &[(&str, fn() -> MFunc)] = &[
        (AGG_SET, agg_set), (LIST_SUM, list_sum), (LIST_REVERSED, list_reversed), (LIST_SORTED, list_sorted),
        (LIST_CONTAINS, list_contains), (LIST_INDEXOF, list_indexof), (LIST_LASTINDEX, list_lastindex), (LIST_RANGE, list_range),
        (LIST_ENUMERATE, list_enumerate), (POW, pow_fn), (LIST_ZIP, list_zip), (COLL_COPY, coll_copy),
        (DICT_KEYS, dict_keys), (DICT_VALUES, dict_values), (DICT_SET_DEFAULT, dict_set_default),
        (DICT_POP, dict_pop), (DICT_MERGE, dict_merge), (LIST_POP, list_pop),
        (LIST_DISTINCT, list_distinct), (LIST_SET_ADD, list_set_add), (LIST_SET_UNION, list_set_union),
        (LIST_SET_INTER, list_set_inter), (LIST_SET_DIFF, list_set_diff), (LIST_COUNT, list_count),
        (LIST_ANY, list_any), (LIST_ALL, list_all), (LIST_MIN, list_min), (LIST_MAX, list_max),
        (RES_NEW, res_new), (LIST_SLICE, list_slice),
    ];
    // Fixpoint: append any helper whose name is referenced by the user program or by an already
    // appended helper.
    loop {
        let mut changed = false;
        let start = base as usize;
        let mut need: Vec<&'static str> = Vec::new();
        {
            let mut refs: BTreeMap<&'static str, Rt> = BTreeMap::new();
            collect(&p.funcs, &mut refs);
            for (n, _) in refs {
                if !names.contains_key(n) { need.push(n); }
            }
        }
        let _ = (start, any_rt);
        for (name, ctor) in extra {
            if need.iter().any(|n| n == name) && !names.contains_key(name) {
                names.insert(name, p.funcs.len() as FuncId);
                p.funcs.push(ctor());
                appended.push(name);
                changed = true;
            }
        }
        if !changed { break; }
    }
    // rtlib emits calls between its own functions using ids relative to the rtlib base; fix them up.
    let rtlib_count = p.funcs.len() as FuncId - base;
    for fi in base as usize..p.funcs.len() {
        for b in &mut p.funcs[fi].blocks {
            for i in &mut b.insts {
                if let MInst::Call { callee: Callee::Direct(t), .. } = i {
                    if *t < rtlib_count {
                        *t += base;
                    }
                }
            }
        }
    }
    let n = p.funcs.len();
    for fi in 0..n {
        for b in &mut p.funcs[fi].blocks {
            for i in &mut b.insts {
                if let MInst::Call { callee, .. } = i {
                    if let Callee::Runtime(rt) = callee {
                        if let Some(name) = rt_name(*rt) {
                            if let Some(&fid) = names.get(name) {
                                *callee = Callee::Direct(fid);
                            }
                        }
                    }
                }
            }
        }
    }
    let _ = appended;
}

fn rt_name(rt: Rt) -> Option<&'static str> {
    Some(match rt {
        Rt::ListNew => LIST_NEW,
        Rt::ListPush => LIST_PUSH,
        Rt::ListGet => LIST_GET,
        Rt::ListSet => LIST_SET,
        Rt::ListLen => LIST_LEN,
        Rt::ListConcat => LIST_CONCAT,
        Rt::ListSlice => LIST_SLICE,
        Rt::DictNew => DICT_NEW,
        Rt::DictSet => DICT_SET,
        Rt::DictGet => DICT_GET,
        Rt::DictGetOr => DICT_GET_OR,
        Rt::DictRemove => DICT_REMOVE,
        Rt::DictLen => DICT_LEN,
        Rt::AggSet => AGG_SET,
        Rt::ListSum => LIST_SUM,
        Rt::ListReversed => LIST_REVERSED,
        Rt::ListSorted => LIST_SORTED,
        Rt::ListContains => LIST_CONTAINS,
        Rt::ListIndexOf => LIST_INDEXOF,
        Rt::ListLastIndex => LIST_LASTINDEX,
        Rt::ListRange => LIST_RANGE,
        Rt::ListEnumerate => LIST_ENUMERATE,
        Rt::Pow => POW,
        Rt::ListZip => LIST_ZIP,
        Rt::CollCopy => COLL_COPY,
        Rt::DictKeys => DICT_KEYS,
        Rt::DictValues => DICT_VALUES,
        Rt::DictSetDefault => DICT_SET_DEFAULT,
        Rt::DictPop => DICT_POP,
        Rt::DictMerge => DICT_MERGE,
        Rt::ListPop => LIST_POP,
        Rt::ListDistinct => LIST_DISTINCT,
        Rt::ListSetAdd => LIST_SET_ADD,
        Rt::ListSetUnion => LIST_SET_UNION,
        Rt::ListSetInter => LIST_SET_INTER,
        Rt::ListSetDiff => LIST_SET_DIFF,
        Rt::ListCount => LIST_COUNT,
        Rt::ListAny => LIST_ANY,
        Rt::ListAll => LIST_ALL,
        Rt::ListMin => LIST_MIN,
        Rt::ListMax => LIST_MAX,
        Rt::ResNew => RES_NEW,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------------------------
// builder
// ---------------------------------------------------------------------------------------------

struct B {
    f: MFunc,
    cur: BlockId,
}

impl B {
    fn new(name: &str, params: &[MTy], ret: MTy) -> Self {
        let mut f = MFunc {
            name: String::from(name),
            param_tys: params.to_vec(),
            ret_ty: ret,
            regs: Vec::new(),
            blocks: Vec::new(),
        };
        let mut pregs = Vec::new();
        for t in params {
            pregs.push(f.new_reg(*t));
        }
        f.blocks.push(MBlock { params: pregs, insts: Vec::new(), term: MTerm::Unreachable });
        B { f, cur: 0 }
    }
    fn r(&self, i: VReg) -> VReg {
        i
    }
    fn reg(&mut self, t: MTy) -> VReg {
        self.f.new_reg(t)
    }
    fn c64(&mut self, v: i64) -> VReg {
        let r = self.reg(MTy::I64);
        self.emit(MInst::Const { dst: r, ty: MTy::I64, val: v });
        r
    }
    fn emit(&mut self, ins: MInst) {
        let i = self.cur as usize;
        self.f.blocks[i].insts.push(ins);
    }
    fn block(&mut self, param_tys: &[MTy]) -> (BlockId, Vec<VReg>) {
        let b = self.f.blocks.len() as BlockId;
        let mut ps = Vec::new();
        for t in param_tys {
            ps.push(self.f.new_reg(*t));
        }
        self.f.blocks.push(MBlock { params: ps.clone(), insts: Vec::new(), term: MTerm::Unreachable });
        (b, ps)
    }
    fn switch(&mut self, b: BlockId) {
        self.cur = b;
    }
    fn jmp(&mut self, t: BlockId) {
        let i = self.cur as usize;
        self.f.blocks[i].term = MTerm::Jmp { target: t, args: Vec::new() };
    }
    fn jmp_arg(&mut self, t: BlockId, args: Vec<VReg>) {
        let i = self.cur as usize;
        self.f.blocks[i].term = MTerm::Jmp { target: t, args };
    }
    fn br(&mut self, cond: VReg, t: BlockId, f: BlockId) {
        let i = self.cur as usize;
        self.f.blocks[i].term = MTerm::Br { cond, t, targs: Vec::new(), f, fargs: Vec::new() };
    }
    fn br_arg(&mut self, cond: VReg, t: BlockId, targs: Vec<VReg>, f: BlockId, fargs: Vec<VReg>) {
        let i = self.cur as usize;
        self.f.blocks[i].term = MTerm::Br { cond, t, targs, f, fargs };
    }
    fn ret(&mut self, v: VReg) {
        let i = self.cur as usize;
        self.f.blocks[i].term = MTerm::Ret { val: v };
    }
    fn cmp(&mut self, pred: MCmp, a: VReg, b: VReg) -> VReg {
        let d = self.reg(MTy::I8);
        self.emit(MInst::Cmp { dst: d, pred, ty: MTy::I64, a, b });
        d
    }
    fn cmp8(&mut self, pred: MCmp, a: VReg, b: VReg) -> VReg {
        let d = self.reg(MTy::I8);
        self.emit(MInst::Cmp { dst: d, pred, ty: MTy::I8, a, b });
        d
    }
    fn bin(&mut self, op: MBin, a: VReg, b: VReg) -> VReg {
        let d = self.reg(MTy::I64);
        self.emit(MInst::Bin { dst: d, op, ty: MTy::I64, a, b });
        d
    }
    fn bin8(&mut self, op: MBin, a: VReg, b: VReg) -> VReg {
        let d = self.reg(MTy::I8);
        self.emit(MInst::Bin { dst: d, op, ty: MTy::I8, a, b });
        d
    }
    fn c8(&mut self, v: i64) -> VReg {
        let r = self.reg(MTy::I8);
        self.emit(MInst::Const { dst: r, ty: MTy::I8, val: v });
        r
    }
    fn select64(&mut self, c: VReg, a: VReg, b: VReg) -> VReg {
        let d = self.reg(MTy::I64);
        self.emit(MInst::Select { dst: d, ty: MTy::I64, cond: c, a, b });
        d
    }
    fn load(&mut self, base: VReg, off: i64) -> VReg {
        let p = self.reg(MTy::Ptr);
        self.emit(MInst::Cast { dst: p, from: MTy::I64, to: MTy::Ptr, src: base });
        let o = self.c64(off);
        let a = self.reg(MTy::Ptr);
        self.emit(MInst::Gep { dst: a, base: p, idx: o, scale: 8 });
        let v = self.reg(MTy::I64);
        self.emit(MInst::Load { dst: v, ty: MTy::I64, addr: a });
        v
    }
    fn store(&mut self, base: VReg, off: i64, val: VReg) {
        let p = self.reg(MTy::Ptr);
        self.emit(MInst::Cast { dst: p, from: MTy::I64, to: MTy::Ptr, src: base });
        let o = self.c64(off);
        let a = self.reg(MTy::Ptr);
        self.emit(MInst::Gep { dst: a, base: p, idx: o, scale: 8 });
        self.emit(MInst::Store { ty: MTy::I64, addr: a, val });
    }
    fn load_idx(&mut self, base: VReg, idx: VReg) -> VReg {
        let p = self.reg(MTy::Ptr);
        self.emit(MInst::Cast { dst: p, from: MTy::I64, to: MTy::Ptr, src: base });
        let a = self.reg(MTy::Ptr);
        self.emit(MInst::Gep { dst: a, base: p, idx, scale: 8 });
        let v = self.reg(MTy::I64);
        self.emit(MInst::Load { dst: v, ty: MTy::I64, addr: a });
        v
    }
    fn store_idx(&mut self, base: VReg, idx: VReg, val: VReg) {
        let p = self.reg(MTy::Ptr);
        self.emit(MInst::Cast { dst: p, from: MTy::I64, to: MTy::Ptr, src: base });
        let a = self.reg(MTy::Ptr);
        self.emit(MInst::Gep { dst: a, base: p, idx, scale: 8 });
        self.emit(MInst::Store { ty: MTy::I64, addr: a, val });
    }
    fn keycmp(&mut self, a: VReg, b: VReg) -> VReg {
        let d = self.reg(MTy::I64);
        self.emit(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::KeyCmp), args: vec![a, b] });
        d
    }
    fn keyeq(&mut self, a: VReg, b: VReg) -> VReg {
        let d = self.reg(MTy::I64);
        self.emit(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::KeyEq), args: vec![a, b] });
        let z = self.c64(0);
        self.cmp(MCmp::Ne, d, z)
    }
    fn call_rt(&mut self, rt: Rt, args: Vec<VReg>) -> VReg {
        let (_, ret) = rt.sig();
        let d = self.reg(ret.unwrap_or(MTy::Unit));
        self.emit(MInst::Call { dst: Some(d), callee: Callee::Runtime(rt), args });
        d
    }
    fn finish(self) -> MFunc {
        self.f
    }
}

// ---------------------------------------------------------------------------------------------
// list helpers
// ---------------------------------------------------------------------------------------------

fn list_new() -> MFunc {
    let mut b = B::new(LIST_NEW, &[], MTy::I64);
    let sz = b.c64(24);
    let h = b.call_rt(Rt::Alloc, vec![sz]);
    b.ret(h);
    b.finish()
}

fn list_push() -> MFunc {
    // (list, v) -> list
    let mut b = B::new(LIST_PUSH, &[MTy::I64, MTy::I64], MTy::I64);
    let (list, v) = (0, 1);
    let len = b.load(list, 0);
    let cap = b.load(list, 1);
    let has_room = b.cmp(MCmp::LtS, len, cap);
    let have = b.block(&[]).0;
    let (grow, _) = b.block(&[]);
    b.br(has_room, have, grow);

    // grow: newcap = cap==0 ? 8 : cap*2; ndata = Alloc(newcap*8); copy len words
    b.switch(grow);
    let zero = b.c64(0);
    let cap0 = b.cmp(MCmp::Eq, cap, zero);
    let eight = b.c64(8);
    let two = b.c64(2);
    let dbl = b.bin(MBin::Mul, cap, two);
    let ncap = b.select64(cap0, eight, dbl);
    let nbytes = b.bin(MBin::Mul, ncap, eight);
    let ndata = b.call_rt(Rt::Alloc, vec![nbytes]);
    let old = b.load(list, 2);
    // copy loop: i = 0; while i < len { ndata[i] = old[i]; i++ }
    let i0 = b.c64(0);
    let cl_ps = b.block(&[MTy::I64]); let ci = cl_ps.1[0]; let cl = cl_ps.0;
    let cd = b.block(&[]).0;
    b.jmp_arg(cl, vec![i0]);
    b.switch(cl);
    let cond2 = b.cmp(MCmp::LtS, ci, len);
    let body = b.block(&[]).0;
    b.br_arg(cond2, body, vec![], cd, vec![]);
    b.switch(body);
    let ov = b.load_idx(old, ci);
    b.store_idx(ndata, ci, ov);
    let one = b.c64(1);
    let ci1 = b.bin(MBin::Add, ci, one);
    b.jmp_arg(cl, vec![ci1]);
    b.switch(cd);
    b.store(list, 2, ndata);
    b.store(list, 1, ncap);
    b.jmp(have);

    b.switch(have);
    let len2 = b.load(list, 0);
    let cap2 = b.load(list, 1);
    let ok2 = b.cmp(MCmp::LtS, len2, cap2);
    let push = b.block(&[]).0;
    let done = b.block(&[]).0;
    b.br(ok2, push, done);
    b.switch(push);
    let data = b.load(list, 2);
    let len3 = b.load(list, 0);
    b.store_idx(data, len3, v);
    let one3 = b.c64(1);
    let nlen = b.bin(MBin::Add, len3, one3);
    b.store(list, 0, nlen);
    b.ret(list);
    b.switch(done);
    b.ret(list);
    b.finish()
}

fn list_get() -> MFunc {
    // (list, idx0) -> i64 (0 if out of range)
    let mut b = B::new(LIST_GET, &[MTy::I64, MTy::I64], MTy::I64);
    let (list, idx) = (0, 1);
    let len = b.load(list, 0);
    let zero = b.c64(0);
    let neg = b.cmp(MCmp::LtS, idx, zero);
    let ge = b.cmp(MCmp::GeS, idx, len);
    let oob = b.bin8(MBin::Or, neg, ge);
    let bad = b.block(&[]).0;
    let good = b.block(&[]).0;
    b.br(oob, bad, good);
    b.switch(bad);
    b.ret(zero);
    b.switch(good);
    let data = b.load(list, 2);
    let v = b.load_idx(data, idx);
    b.ret(v);
    b.finish()
}

fn list_set() -> MFunc {
    // (list, idx0, v) -> list
    let mut b = B::new(LIST_SET, &[MTy::I64, MTy::I64, MTy::I64], MTy::I64);
    let (list, idx, v) = (0, 1, 2);
    let len = b.load(list, 0);
    let ge = b.cmp(MCmp::GeS, idx, len);
    let inr = b.block(&[]).0;
    let ext = b.block(&[]).0;
    b.br(ge, ext, inr);
    b.switch(inr);
    let data = b.load(list, 2);
    b.store_idx(data, idx, v);
    b.ret(list);

    // ext: while len <= idx: push 0 into list (grow capacity as needed). Use push loop counter.
    b.switch(ext);
    let el_ps = b.block(&[MTy::I64]); let k = el_ps.1[0]; let el = el_ps.0;
    let ed = b.block(&[]).0;
    b.jmp_arg(el, vec![len]);
    b.switch(el);
    let cond = b.cmp(MCmp::LeS, k, idx);
    let eb = b.block(&[]).0;
    b.br_arg(cond, eb, vec![], ed, vec![]);
    b.switch(eb);
    // push 0 at index k via direct capacity handling: if k >= cap grow
    let cap = b.load(list, 1);
    let need_grow = b.cmp(MCmp::GeS, k, cap);
    let grow = b.block(&[]).0;
    let after = b.block(&[]).0;
    b.br(need_grow, grow, after);
    b.switch(grow);
    let zero = b.c64(0);
    let is0 = b.cmp(MCmp::Eq, cap, zero);
    let eight = b.c64(8);
    let two = b.c64(2);
    let dbl = b.bin(MBin::Mul, cap, two);
    let ncap = b.select64(is0, eight, dbl);
    let nbytes = b.bin(MBin::Mul, ncap, eight);
    let ndata = b.call_rt(Rt::Alloc, vec![nbytes]);
    let old = b.load(list, 2);
    let i0 = b.c64(0);
    let cl_ps = b.block(&[MTy::I64]); let ci = cl_ps.1[0]; let cl = cl_ps.0;
    let cd = b.block(&[]).0;
    b.jmp_arg(cl, vec![i0]);
    b.switch(cl);
    let c = b.cmp(MCmp::LtS, ci, k);
    let cb = b.block(&[]).0;
    b.br_arg(c, cb, vec![], cd, vec![]);
    b.switch(cb);
    let ov = b.load_idx(old, ci);
    b.store_idx(ndata, ci, ov);
    let one = b.c64(1);
    let ci1 = b.bin(MBin::Add, ci, one);
    b.jmp_arg(cl, vec![ci1]);
    b.switch(cd);
    b.store(list, 2, ndata);
    b.store(list, 1, ncap);
    b.jmp(after);
    b.switch(after);
    let data2 = b.load(list, 2);
    let zero2 = b.c64(0);
    b.store_idx(data2, k, zero2);
    let one2 = b.c64(1);
    let k1 = b.bin(MBin::Add, k, one2);
    b.jmp_arg(el, vec![k1]);
    b.switch(ed);
    // after extension: len = idx+1 (the loop wrote through idx)
    let idx1 = { let __t = b.c64(1); b.bin(MBin::Add, idx, __t) };
    b.store(list, 0, idx1);
    let data3 = b.load(list, 2);
    b.store_idx(data3, idx, v);
    b.ret(list);
    b.finish()
}

fn list_len() -> MFunc {
    let mut b = B::new(LIST_LEN, &[MTy::I64], MTy::I64);
    let list = 0;
    let zero = b.c64(0);
    let isz = b.cmp(MCmp::Eq, list, zero);
    let z = b.block(&[]).0;
    let nz = b.block(&[]).0;
    b.br(isz, z, nz);
    b.switch(z);
    b.ret(zero);
    b.switch(nz);
    let len = b.load(list, 0);
    b.ret(len);
    b.finish()
}

/// Emit a loop that appends every element of list `src` to list handle `dst`, returning the
/// final list handle (it may change when push grows capacity). Thread `dst` and `i` through the
/// loop block's params.
fn push_all(b: &mut B, dst: VReg, src: VReg, push_fid: FuncId) -> VReg {
    let n = b.load(src, 0);
    let i0 = b.c64(0);
    let loop_entry = b.block(&[]).0;
    b.jmp(loop_entry);
    b.switch(loop_entry);
    let hl_ps = b.block(&[MTy::I64, MTy::I64]); let cur = hl_ps.1[0]; let i = hl_ps.1[1]; let hl = hl_ps.0;
    let done_ps = b.block(&[MTy::I64]); let out = done_ps.1[0]; let done = done_ps.0;
    b.jmp_arg(hl, vec![dst, i0]);
    b.switch(hl);
    let c = b.cmp(MCmp::LtS, i, n);
    let body = b.block(&[]).0;
    b.br_arg(c, body, vec![], done, vec![cur]);
    b.switch(body);
    let data = b.load(src, 2);
    let v = b.load_idx(data, i);
    let d = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(d), callee: Callee::Direct(push_fid), args: vec![cur, v] });
    let one = b.c64(1);
    let i1 = b.bin(MBin::Add, i, one);
    b.jmp_arg(hl, vec![d, i1]);
    b.switch(done);
    out
}

fn list_concat() -> MFunc {
    // (a, b) -> new list
    let mut b = B::new(LIST_CONCAT, &[MTy::I64, MTy::I64], MTy::I64);
    let (a, bb) = (0, 1);
    let sz = b.c64(24);
    let out0 = b.call_rt(Rt::Alloc, vec![sz]);
    let out1 = push_all(&mut b, out0, a, 1); // fid 1 = list_push (index within rtlib funcs)
    let out2 = push_all(&mut b, out1, bb, 1);
    b.ret(out2);
    b.finish()
}

/// `(list, start, end) -> new list` with elements in `[start, end)` clamped to bounds.
fn list_slice() -> MFunc {
    let mut b = B::new(LIST_SLICE, &[MTy::I64, MTy::I64, MTy::I64], MTy::I64);
    let (list, a, e) = (0, 1, 2);
    let n = b.load(list, 0);
    let zero = b.c64(0);
    let one = b.c64(1);
    // clamp a to [0, n]
    let a_lt0 = b.cmp(MCmp::LtS, a, zero);
    let a1 = b.select64(a_lt0, zero, a);
    let a_gtn = b.cmp(MCmp::GtS, a1, n);
    let a2 = b.select64(a_gtn, n, a1);
    // clamp e to [0, n], then at least a2
    let e_lt0 = b.cmp(MCmp::LtS, e, zero);
    let e1 = b.select64(e_lt0, zero, e);
    let e_gtn = b.cmp(MCmp::GtS, e1, n);
    let e2 = b.select64(e_gtn, n, e1);
    let e_lt_a = b.cmp(MCmp::LtS, e2, a2);
    let e3 = b.select64(e_lt_a, a2, e2);
    let out = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(out), callee: Callee::Direct(0), args: alloc::vec![] });
    let hl_ps = b.block(&[MTy::I64, MTy::I64]);
    let hl = hl_ps.0; let cur = hl_ps.1[0]; let i = hl_ps.1[1];
    let done_ps = b.block(&[MTy::I64]);
    let done = done_ps.0; let res = done_ps.1[0];
    b.jmp_arg(hl, vec![out, a2]);
    b.switch(hl);
    let cond = b.cmp(MCmp::LtS, i, e3);
    let body = b.block(&[]).0;
    b.br_arg(cond, body, vec![], done, vec![cur]);
    b.switch(body);
    let data = b.load(list, 2);
    let v = b.load_idx(data, i);
    let d = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(d), callee: Callee::Direct(1), args: vec![cur, v] });
    let i1 = b.bin(MBin::Add, i, one);
    b.jmp_arg(hl, vec![d, i1]);
    b.switch(done);
    b.ret(res);
    b.finish()
}

// ---------------------------------------------------------------------------------------------
// dict helpers
// ---------------------------------------------------------------------------------------------

fn dict_new() -> MFunc {
    // Dict header: [count @0][entries_ptr @8][tag = -2 @16]. Lists carry [len][cap][data_ptr]
    // where word @16 is a data pointer (never -2), so the tag discriminates dict vs list at
    // runtime — frontends index both lists and dicts through the polymorphic DictGet/DictSet ops.
    let mut b = B::new(DICT_NEW, &[], MTy::I64);
    let sz = b.c64(24);
    let h = b.call_rt(Rt::Alloc, vec![sz]);
    let minus2 = b.c64(-2);
    b.store(h, 2, minus2);
    b.ret(h);
    b.finish()
}

/// `d[2] == -2` -> dict, else list/other.
fn is_dict(b: &mut B, d: VReg) -> VReg {
    let w2 = b.load(d, 2);
    let minus2 = b.c64(-2);
    b.cmp(MCmp::Eq, w2, minus2)
}

fn dict_set() -> MFunc {
    // (coll, k, v) -> coll: dict insert/update, or list set (grows).
    let mut b = B::new(DICT_SET, &[MTy::I64, MTy::I64, MTy::I64], MTy::I64);
    let (d, k, v) = (0, 1, 2);
    let isd = is_dict(&mut b, d);
    let __bp_dict_bb = b.block(&[]); let dict_bb = __bp_dict_bb.0;
    let __bp_list_bb = b.block(&[]); let list_bb = __bp_list_bb.0;
    b.br(isd, dict_bb, list_bb);
    b.switch(list_bb);
    let ls = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(ls), callee: Callee::Direct(3), args: alloc::vec![d, k, v] });
    b.ret(ls);
    b.switch(dict_bb);
    let n = b.load(d, 0);
    let entries = b.load(d, 1);
    let i0 = b.c64(0);
    let hl_ps = b.block(&[MTy::I64]);
    let hl = hl_ps.0;
    let i = hl_ps.1[0];
    let found_ps = b.block(&[MTy::I64]);
    let found = found_ps.0;
    let fi = found_ps.1[0];
    let miss = b.block(&[]).0;
    b.jmp_arg(hl, vec![i0]);
    b.switch(hl);
    let c = b.cmp(MCmp::LtS, i, n);
    let body = b.block(&[]).0;
    b.br_arg(c, body, vec![], miss, vec![]);
    b.switch(body);
    let two = b.c64(2);
    let idx2 = b.bin(MBin::Mul, i, two);
    let key = b.load_idx(entries, idx2);
    let eq = b.keyeq(key, k);
    let one = b.c64(1);
    let i1 = b.bin(MBin::Add, i, one);
    b.br_arg(eq, found, vec![i], hl, vec![i1]);
    // found: entries[fi*2+1] = v
    b.switch(found);
    let f2 = b.bin(MBin::Mul, fi, two);
    let fv = b.bin(MBin::Add, f2, one);
    let e2 = b.load(d, 1);
    b.store_idx(e2, fv, v);
    b.ret(d);
    // miss: append pair
    b.switch(miss);
    let n2 = b.load(d, 0);
    let one2 = b.c64(1);
    let n3 = b.bin(MBin::Add, n2, one2);
    let two2 = b.c64(2);
    let words = b.bin(MBin::Mul, n3, two2);
    let eight = b.c64(8);
    let bytes = b.bin(MBin::Mul, words, eight);
    let nent = b.call_rt(Rt::Alloc, vec![bytes]);
    let old = b.load(d, 1);
    let oldn = b.bin(MBin::Mul, n2, two2);
    let j0 = b.c64(0);
    let cl_ps = b.block(&[MTy::I64]); let cl = cl_ps.0; let j = cl_ps.1[0];
    let cd = b.block(&[]).0;
    b.jmp_arg(cl, vec![j0]);
    b.switch(cl);
    let cc = b.cmp(MCmp::LtS, j, oldn);
    let cb = b.block(&[]).0;
    b.br_arg(cc, cb, vec![], cd, vec![]);
    b.switch(cb);
    let ov = b.load_idx(old, j);
    b.store_idx(nent, j, ov);
    let one_b = b.c64(1);
    let j1 = b.bin(MBin::Add, j, one_b);
    b.jmp_arg(cl, vec![j1]);
    b.switch(cd);
    let kpos = b.bin(MBin::Mul, n2, two2);
    b.store_idx(nent, kpos, k);
    let one_c = b.c64(1);
    let vpos = b.bin(MBin::Add, kpos, one_c);
    b.store_idx(nent, vpos, v);
    b.store(d, 1, nent);
    b.store(d, 0, n3);
    b.ret(d);
    b.finish()
}

fn dict_get() -> MFunc {
    // (coll, key) -> value; dispatches: dict lookup or list index (0-based) or 0.
    let mut b = B::new(DICT_GET, &[MTy::I64, MTy::I64], MTy::I64);
    let (d, k) = (0, 1);
    let z = b.c64(0);
    let isd = is_dict(&mut b, d);
    let __bp_dict_bb = b.block(&[]); let dict_bb = __bp_dict_bb.0;
    let __bp_list_bb = b.block(&[]); let list_bb = __bp_list_bb.0;
    b.br(isd, dict_bb, list_bb);
    b.switch(list_bb);
    // list_get is relative id 2
    let lg = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(lg), callee: Callee::Direct(2), args: alloc::vec![d, k] });
    b.ret(lg);
    b.switch(dict_bb);
    let n = b.load(d, 0);
    let entries = b.load(d, 1);
    let i0 = b.c64(0);
    let hl_ps = b.block(&[MTy::I64]); let hl = hl_ps.0; let i = hl_ps.1[0];
    let found_ps = b.block(&[MTy::I64]); let found = found_ps.0; let fv = found_ps.1[0];
    let miss = b.block(&[]).0;
    b.jmp_arg(hl, vec![i0]);
    b.switch(hl);
    let c = b.cmp(MCmp::LtS, i, n);
    let body = b.block(&[]).0;
    b.br_arg(c, body, vec![], miss, vec![]);
    b.switch(body);
    let two = b.c64(2);
    let idx2 = b.bin(MBin::Mul, i, two);
    let key = b.load_idx(entries, idx2);
    let eq = b.keyeq(key, k);
    let one = b.c64(1);
    let i1 = b.bin(MBin::Add, i, one);
    let vpos = b.bin(MBin::Add, idx2, one);
    let val = b.load_idx(entries, vpos);
    b.br_arg(eq, found, vec![val], hl, vec![i1]);
    b.switch(found);
    b.ret(fv);
    b.switch(miss);
    b.ret(z);
    b.finish()
}

fn dict_get_or() -> MFunc {
    let mut b = B::new(DICT_GET_OR, &[MTy::I64, MTy::I64, MTy::I64], MTy::I64);
    let (d, k, dflt) = (0, 1, 2);
    let isd = is_dict(&mut b, d);
    let __bp_dict_bb = b.block(&[]); let dict_bb = __bp_dict_bb.0;
    let __bp_list_bb = b.block(&[]); let list_bb = __bp_list_bb.0;
    b.br(isd, dict_bb, list_bb);
    b.switch(list_bb);
    let lg = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(lg), callee: Callee::Direct(2), args: alloc::vec![d, k] });
    b.ret(lg);
    b.switch(dict_bb);
    let n = b.load(d, 0);
    let entries = b.load(d, 1);
    let i0 = b.c64(0);
    let hl_ps = b.block(&[MTy::I64]); let hl = hl_ps.0; let i = hl_ps.1[0];
    let found_ps = b.block(&[MTy::I64]); let found = found_ps.0; let fv = found_ps.1[0];
    let miss = b.block(&[]).0;
    b.jmp_arg(hl, vec![i0]);
    b.switch(hl);
    let c = b.cmp(MCmp::LtS, i, n);
    let body = b.block(&[]).0;
    b.br_arg(c, body, vec![], miss, vec![]);
    b.switch(body);
    let two = b.c64(2);
    let idx2 = b.bin(MBin::Mul, i, two);
    let key = b.load_idx(entries, idx2);
    let eq = b.keyeq(key, k);
    let one = b.c64(1);
    let i1 = b.bin(MBin::Add, i, one);
    let vpos = b.bin(MBin::Add, idx2, one);
    let val = b.load_idx(entries, vpos);
    b.br_arg(eq, found, vec![val], hl, vec![i1]);
    b.switch(found);
    b.ret(fv);
    b.switch(miss);
    b.ret(dflt);
    b.finish()
}

fn dict_remove() -> MFunc {
    // (d, k) -> d: on hit, shift pairs after it left by one pair, n--
    let mut b = B::new(DICT_REMOVE, &[MTy::I64, MTy::I64], MTy::I64);
    let (d, k) = (0, 1);
    let isd = is_dict(&mut b, d);
    let __bp_dict_bb = b.block(&[]); let dict_bb = __bp_dict_bb.0;
    let __bp_list_bb = b.block(&[]); let list_bb = __bp_list_bb.0;
    b.br(isd, dict_bb, list_bb);
    b.switch(list_bb);
    b.ret(d);
    b.switch(dict_bb);
    let n = b.load(d, 0);
    let entries = b.load(d, 1);
    let i0 = b.c64(0);
    let hl_ps = b.block(&[MTy::I64]); let i = hl_ps.1[0]; let hl = hl_ps.0;
    let found_ps = b.block(&[MTy::I64]); let fi = found_ps.1[0]; let found = found_ps.0;
    let miss = b.block(&[]).0;
    b.jmp_arg(hl, vec![i0]);
    b.switch(hl);
    let c = b.cmp(MCmp::LtS, i, n);
    let body = b.block(&[]).0;
    b.br_arg(c, body, vec![], miss, vec![]);
    b.switch(body);
    let two = b.c64(2);
    let idx2 = b.bin(MBin::Mul, i, two);
    let key = b.load_idx(entries, idx2);
    let eq = b.keyeq(key, k);
    let one = b.c64(1);
    let i1 = b.bin(MBin::Add, i, one);
    b.br_arg(eq, found, vec![i], hl, vec![i1]);
    b.switch(miss);
    b.ret(d);
    // found: shift j from fi while j < n-1: entries[j*2..+2] = entries[(j+1)*2..+2]
    b.switch(found);
    let n2 = b.load(d, 0);
    let one2 = b.c64(1);
    let nm1 = b.bin(MBin::Sub, n2, one2);
    let sl_ps = b.block(&[MTy::I64]); let j = sl_ps.1[0]; let sl = sl_ps.0;
    let sd = b.block(&[]).0;
    b.jmp_arg(sl, vec![fi]);
    b.switch(sl);
    let sc = b.cmp(MCmp::LtS, j, nm1);
    let sb = b.block(&[]).0;
    b.br_arg(sc, sb, vec![], sd, vec![]);
    b.switch(sb);
    let j2 = b.bin(MBin::Mul, j, two);
    let jp = b.bin(MBin::Add, j, one2);
    let jp2 = b.bin(MBin::Mul, jp, two);
    let eind = b.load(d, 1);
    let kk = b.load_idx(eind, jp2);
    let jp2_1 = b.bin(MBin::Add, jp2, one2);
    let vv = b.load_idx(eind, jp2_1);
    b.store_idx(eind, j2, kk);
    let j2_1 = b.bin(MBin::Add, j2, one2);
    b.store_idx(eind, j2_1, vv);
    let jj = b.bin(MBin::Add, j, one2);
    b.jmp_arg(sl, vec![jj]);
    b.switch(sd);
    b.store(d, 0, nm1);
    b.ret(d);
    b.finish()
}

fn dict_len() -> MFunc {
    // (coll) -> length (dict count or list len)
    let mut b = B::new(DICT_LEN, &[MTy::I64], MTy::I64);
    let d = 0;
    let zero = b.c64(0);
    let isd = is_dict(&mut b, d);
    let __bp_dict_bb = b.block(&[]); let dict_bb = __bp_dict_bb.0;
    let __bp_list_bb = b.block(&[]); let list_bb = __bp_list_bb.0;
    b.br(isd, dict_bb, list_bb);
    b.switch(list_bb);
    let ll = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(ll), callee: Callee::Direct(4), args: alloc::vec![d] });
    b.ret(ll);
    b.switch(dict_bb);
    let isz = b.cmp(MCmp::Eq, d, zero);
    let __bp_z = b.block(&[]); let z = __bp_z.0;
    let __bp_nz = b.block(&[]); let nz = __bp_nz.0;
    b.br(isz, z, nz);
    b.switch(z);
    b.ret(zero);
    b.switch(nz);
    let n = b.load(d, 0);
    b.ret(n);
    b.finish()
}

/// `__rt_agg_set(agg, idx, val) -> new_agg`: aggregate block layout is `[len @0][e0 @8]...`.
/// Allocates a fresh block of (len+1) words, copies the old words, stores `val` at `1+idx`.
fn agg_set() -> MFunc {
    let mut b = B::new(AGG_SET, &[MTy::I64, MTy::I64, MTy::I64], MTy::I64);
    let (agg, idx, val) = (0, 1, 2);
    let len = b.load(agg, 0);
    let one0 = b.c64(1);
    let words = b.bin(MBin::Add, len, one0);
    let eight = b.c64(8);
    let bytes = b.bin(MBin::Mul, words, eight);
    let newp = b.call_rt(Rt::Alloc, vec![bytes]);
    // copy loop: i = 0; while i < len+1 { new[i] = old[i]; i++ }
    let i0 = b.c64(0);
    let cl_ps = b.block(&[MTy::I64]);
    let hl = cl_ps.0;
    let ci = cl_ps.1[0];
    let (cd, _) = b.block(&[]);
    b.jmp_arg(hl, vec![i0]);
    b.switch(hl);
    let cond = b.cmp(MCmp::LtS, ci, words);
    let (body, _) = b.block(&[]);
    b.br_arg(cond, body, vec![], cd, vec![]);
    b.switch(body);
    let ov = b.load_idx(agg, ci);
    b.store_idx(newp, ci, ov);
    let one = b.c64(1);
    let ci1 = b.bin(MBin::Add, ci, one);
    b.jmp_arg(hl, vec![ci1]);
    b.switch(cd);
    // newp[idx+1] = val
    let one2 = b.c64(1);
    let pos = b.bin(MBin::Add, idx, one2);
    b.store_idx(newp, pos, val);
    b.ret(newp);
    b.finish()
}

// ---------------------------------------------------------------------------------------------
// task wrappers: uniform `(argbuf: Ptr) -> I64` entry for every task target function.
// ---------------------------------------------------------------------------------------------

/// For every function in `p`, append a wrapper `__task_wrap_{fi}(argbuf: Ptr) -> I64` that loads
/// its parameters (up to 6 i64 words) from `argbuf` and calls the function, returning the result
/// as an i64 (0 for Unit). Targets that dispatch async tasks through a function pointer or a
/// runtime function index use these uniform wrappers.
pub fn link_task_wrappers(p: &mut MProgram) {
    let need = p.funcs.iter().any(|f| {
        f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i,
            MInst::Call { callee: Callee::Runtime(Rt::Spawn | Rt::SpawnArgs), .. })))
    });
    if !need {
        return;
    }
    let orig = p.funcs.len();
    let mut wrappers = Vec::new();
    for fi in 0..orig {
        let target = &p.funcs[fi];
        let mut w = MFunc {
            name: format!("__task_wrap_{}", fi),
            param_tys: alloc::vec![MTy::Ptr],
            ret_ty: MTy::I64,
            regs: alloc::vec![MTy::Ptr],
            blocks: Vec::new(),
        };
        let mut insts: Vec<MInst> = Vec::new();
        let mut call_args: Vec<VReg> = Vec::new();
        for (k, pt) in target.param_tys.iter().enumerate().take(6) {
            let idx = w.new_reg(MTy::I64);
            insts.push(MInst::Const { dst: idx, ty: MTy::I64, val: 8 + (k as i64) * 8 });
            let addr = w.new_reg(MTy::Ptr);
            insts.push(MInst::Gep { dst: addr, base: 0, idx, scale: 1 });
            let raw = w.new_reg(MTy::I64);
            insts.push(MInst::Load { dst: raw, ty: MTy::I64, addr });
            let a = w.new_reg(*pt);
            if *pt == MTy::I64 {
                insts.push(MInst::Copy { dst: a, src: raw });
            } else {
                insts.push(MInst::Cast { dst: a, from: MTy::I64, to: *pt, src: raw });
            }
            call_args.push(a);
        }
        let ret = w.new_reg(MTy::I64);
        if target.ret_ty == MTy::Unit {
            insts.push(MInst::Call { dst: None, callee: Callee::Direct(fi as FuncId), args: call_args });
            insts.push(MInst::Const { dst: ret, ty: MTy::I64, val: 0 });
        } else {
            let tmp = w.new_reg(target.ret_ty);
            insts.push(MInst::Call { dst: Some(tmp), callee: Callee::Direct(fi as FuncId), args: call_args });
            if target.ret_ty == MTy::I64 {
                insts.push(MInst::Copy { dst: ret, src: tmp });
            } else {
                insts.push(MInst::Cast { dst: ret, from: target.ret_ty, to: MTy::I64, src: tmp });
            }
        }
        w.blocks.push(MBlock { params: alloc::vec![0], insts, term: MTerm::Ret { val: ret } });
        wrappers.push(w);
    }
    let mut wrapper_ids = Vec::new();
    for w in wrappers {
        wrapper_ids.push(p.funcs.len() as FuncId);
        p.funcs.push(w);
    }
    // __task_call(argbuf: Ptr) -> I64: reads fidx = *(i64*)argbuf and calls the matching wrapper.
    let mut d = MFunc {
        name: String::from("__task_call"),
        param_tys: alloc::vec![MTy::Ptr],
        ret_ty: MTy::I64,
        regs: alloc::vec![MTy::Ptr],
        blocks: Vec::new(),
    };
    let fidx = d.new_reg(MTy::I64);
    let mut first_insts = Vec::new();
    first_insts.push(MInst::Load { dst: fidx, ty: MTy::I64, addr: 0 });
    // block 0: dispatch chain; blocks 1..=orig: call wrapper i; final: return 0
    let check_blocks_start = 1u32;
    let call_blocks_start = check_blocks_start + orig as u32;
    let default_block = call_blocks_start + orig as u32;
    let cmp_regs: Vec<VReg> = (0..orig).map(|_| d.new_reg(MTy::I8)).collect();
    for i in 0..orig {
        let ci = d.new_reg(MTy::I64);
        first_insts.push(MInst::Const { dst: ci, ty: MTy::I64, val: i as i64 });
        let nxt = if i + 1 < orig { check_blocks_start + i as u32 + 1 } else { default_block };
        first_insts.push(MInst::Cmp { dst: cmp_regs[i], pred: MCmp::Eq, ty: MTy::I64, a: fidx, b: ci });
        // build the dispatch block inline below
        let _ = nxt;
    }
    // Simpler: emit one block per comparison as separate blocks.
    d = MFunc {
        name: String::from("__task_call"),
        param_tys: alloc::vec![MTy::Ptr],
        ret_ty: MTy::I64,
        regs: alloc::vec![MTy::Ptr],
        blocks: Vec::new(),
    };
    let fidx = d.new_reg(MTy::I64);
    let load_i = MInst::Load { dst: fidx, ty: MTy::I64, addr: 0 };
    // blocks: 0 = entry (compare fidx==0 -> block1 else block2), for each i: check block, call block
    let mut blocks: Vec<MBlock> = Vec::new();
    // reserve block ids: 0 entry; for i in 0..orig: (2*i+1) = check_i, (2*i+2)=call_i ... simpler:
    // 0 entry; for i: check block = 1 + 2*i, call block = 2 + 2*i; default = 1 + 2*orig.
    let n_blocks = 1 + 2 * orig + 1;
    for _ in 0..n_blocks {
        blocks.push(MBlock { params: Vec::new(), insts: Vec::new(), term: MTerm::Unreachable });
    }
    let default_b = (1 + 2 * orig) as BlockId;
    // entry
    let first_check = if orig > 0 { 1 } else { default_b };
    let c0 = d.new_reg(MTy::I64);
    blocks[0].insts.push(load_i);
    blocks[0].insts.push(MInst::Const { dst: c0, ty: MTy::I64, val: 0 });
    let cnd0 = d.new_reg(MTy::I8);
    blocks[0].insts.push(MInst::Cmp { dst: cnd0, pred: MCmp::Eq, ty: MTy::I64, a: fidx, b: c0 });
    blocks[0].term = MTerm::Br { cond: cnd0, t: first_check, targs: Vec::new(), f: if orig > 1 { 3 } else { default_b }, fargs: Vec::new() };
    for i in 0..orig {
        let check_b = (1 + 2 * i) as usize;
        let call_b = (2 + 2 * i) as usize;
        if i > 0 {
            let ci = d.new_reg(MTy::I64);
            blocks[check_b].insts.push(MInst::Const { dst: ci, ty: MTy::I64, val: i as i64 });
            let cnd = d.new_reg(MTy::I8);
            blocks[check_b].insts.push(MInst::Cmp { dst: cnd, pred: MCmp::Eq, ty: MTy::I64, a: fidx, b: ci });
            let next = if i + 1 < orig { (1 + 2 * (i + 1)) as BlockId } else { default_b };
            blocks[check_b].term = MTerm::Br { cond: cnd, t: call_b as BlockId, targs: Vec::new(), f: next, fargs: Vec::new() };
        } else {
            blocks[check_b].term = MTerm::Jmp { target: call_b as BlockId, args: Vec::new() };
        }
        let r = d.new_reg(MTy::I64);
        blocks[call_b].insts.push(MInst::Call { dst: Some(r), callee: Callee::Direct(wrapper_ids[i]), args: alloc::vec![0] });
        blocks[call_b].term = MTerm::Ret { val: r };
    }
    let z = d.new_reg(MTy::I64);
    blocks[default_b as usize].insts.push(MInst::Const { dst: z, ty: MTy::I64, val: 0 });
    blocks[default_b as usize].term = MTerm::Ret { val: z };
    d.blocks = blocks;
    // entry block param 0 = argbuf (the function's one parameter)
    d.blocks[0].params = alloc::vec![0];
    p.funcs.push(d);
}

// ---------------------------------------------------------------------------------------------
// list builtins (helper bodies call list ops by relative ids: 0=new,1=push,2=get,3=set,4=len,5=concat)
// ---------------------------------------------------------------------------------------------

fn list_sum() -> MFunc {
    // (list) -> sum of elements
    let mut b = B::new(LIST_SUM, &[MTy::I64], MTy::I64);
    let list = 0;
    let n = b.load(list, 0);
    let i0 = b.c64(0);
    let acc0 = b.c64(0);
    let __bp_hl = b.block(&[MTy::I64, MTy::I64]); let hl = __bp_hl.0; let i = __bp_hl.1[0]; let acc = __bp_hl.1[1];
    let __bp_cd = b.block(&[MTy::I64]); let cd = __bp_cd.0; let s = __bp_cd.1[0];
    b.jmp_arg(hl, vec![i0, acc0]);
    b.switch(hl);
    let cond = b.cmp(MCmp::LtS, i, n);
    let __bp_body = b.block(&[]); let body = __bp_body.0;
    b.br_arg(cond, body, vec![], cd, vec![acc]);
    b.switch(body);
    let data = b.load(list, 2);
    let v = b.load_idx(data, i);
    let na = b.bin(MBin::Add, acc, v);
    let one = b.c64(1);
    let i1 = b.bin(MBin::Add, i, one);
    b.jmp_arg(hl, vec![i1, na]);
    b.switch(cd);
    b.ret(s);
    b.finish()
}

fn list_reversed() -> MFunc {
    // (list) -> new list with elements in reverse order
    let mut b = B::new(LIST_REVERSED, &[MTy::I64], MTy::I64);
    let list = 0;
    let n = b.load(list, 0);
    // use list_new via direct id 0
    let out = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(out), callee: Callee::Direct(0), args: alloc::vec![] });
    let i0 = b.c64(0);
    let __bp_hl = b.block(&[MTy::I64]); let hl = __bp_hl.0; let i = __bp_hl.1[0];
    let __bp_cd = b.block(&[]); let cd = __bp_cd.0;
    b.jmp_arg(hl, vec![i0]);
    b.switch(hl);
    let cond = b.cmp(MCmp::LtS, i, n);
    let __bp_body = b.block(&[]); let body = __bp_body.0;
    b.br_arg(cond, body, vec![], cd, vec![]);
    b.switch(body);
    let one = b.c64(1);
    let n1 = b.bin(MBin::Sub, n, one);
    let idx = b.bin(MBin::Sub, n1, i);
    let data = b.load(list, 2);
    let v = b.load_idx(data, idx);
    let r = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(r), callee: Callee::Direct(1), args: alloc::vec![out, v] });
    let i1 = b.bin(MBin::Add, i, one);
    b.jmp_arg(hl, vec![i1]);
    b.switch(cd);
    b.ret(out);
    b.finish()
}

fn list_sorted() -> MFunc {
    // (list) -> sorted copy: copy elements into a fresh array, insertion sort, build a new list.
    let mut b = B::new(LIST_SORTED, &[MTy::I64], MTy::I64);
    let list = 0;
    let n = b.load(list, 0);
    let src = b.load(list, 2);
    let eight = b.c64(8);
    let bytes = b.bin(MBin::Mul, n, eight);
    let arr = b.call_rt(Rt::Alloc, vec![bytes]);
    let i0 = b.c64(0);
    let __bp_cl = b.block(&[MTy::I64]); let cl = __bp_cl.0; let ci = __bp_cl.1[0];
    let __bp_cd = b.block(&[]); let cd = __bp_cd.0;
    b.jmp_arg(cl, vec![i0]);
    b.switch(cl);
    let cond = b.cmp(MCmp::LtS, ci, n);
    let __bp_cb = b.block(&[]); let cb = __bp_cb.0;
    b.br_arg(cond, cb, vec![], cd, vec![]);
    b.switch(cb);
    let v = b.load_idx(src, ci);
    b.store_idx(arr, ci, v);
    let one = b.c64(1);
    let ci1 = b.bin(MBin::Add, ci, one);
    b.jmp_arg(cl, vec![ci1]);
    b.switch(cd);
    // outer loop i = 1..n
    let one0 = b.c64(1);
    let __bp_ol = b.block(&[MTy::I64]); let ol = __bp_ol.0; let oi = __bp_ol.1[0];
    let __bp_od = b.block(&[]); let od = __bp_od.0;
    b.jmp_arg(ol, vec![one0]);
    b.switch(ol);
    let ocond = b.cmp(MCmp::LtS, oi, n);
    let __bp_ob = b.block(&[]); let ob = __bp_ob.0;
    b.br_arg(ocond, ob, vec![], od, vec![]);
    b.switch(ob);
    let key = b.load_idx(arr, oi);
    let one1 = b.c64(1);
    let j0 = b.bin(MBin::Sub, oi, one1);
    // inner loop with (j, done) block params: j moves down while j>=0 && arr[j]>key
    let __bp_il = b.block(&[MTy::I64]); let il = __bp_il.0; let j = __bp_il.1[0];
    let __bp_idone = b.block(&[MTy::I64]); let idone = __bp_idone.0; let jstop = __bp_idone.1[0];
    b.jmp_arg(il, vec![j0]);
    b.switch(il);
    let zero = b.c64(0);
    let jge = b.cmp(MCmp::GeS, j, zero);
    let __bp_ichk = b.block(&[]); let ichk = __bp_ichk.0;
    let __bp_jend = b.block(&[]); let jend = __bp_jend.0;
    b.br_arg(jge, ichk, vec![], jend, vec![]);
    b.switch(ichk);
    let je = b.load_idx(arr, j);
    let cmpv = b.keycmp(je, key);
    let zero_c = b.c64(0);
    let gt = b.cmp(MCmp::GtS, cmpv, zero_c);
    let __bp_ishift = b.block(&[]); let ishift = __bp_ishift.0;
    b.br_arg(gt, ishift, vec![], jend, vec![]);
    b.switch(ishift);
    let one2 = b.c64(1);
    let jp1 = b.bin(MBin::Add, j, one2);
    b.store_idx(arr, jp1, je);
    let one3 = b.c64(1);
    let jm1 = b.bin(MBin::Sub, j, one3);
    b.jmp_arg(il, vec![jm1]);
    b.switch(jend);
    b.jmp_arg(idone, vec![j]);
    b.switch(idone);
    let one4 = b.c64(1);
    let pos = b.bin(MBin::Add, jstop, one4);
    b.store_idx(arr, pos, key);
    let one5 = b.c64(1);
    let oi1 = b.bin(MBin::Add, oi, one5);
    b.jmp_arg(ol, vec![oi1]);
    b.switch(od);
    // build output list from arr
    let out = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(out), callee: Callee::Direct(0), args: alloc::vec![] });
    let i0b = b.c64(0);
    let __bp_pl = b.block(&[MTy::I64]); let pl = __bp_pl.0; let pi = __bp_pl.1[0];
    let __bp_pd = b.block(&[]); let pd = __bp_pd.0;
    b.jmp_arg(pl, vec![i0b]);
    b.switch(pl);
    let pcond = b.cmp(MCmp::LtS, pi, n);
    let __bp_pb = b.block(&[]); let pb = __bp_pb.0;
    b.br_arg(pcond, pb, vec![], pd, vec![]);
    b.switch(pb);
    let pv = b.load_idx(arr, pi);
    let pr = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(pr), callee: Callee::Direct(1), args: alloc::vec![out, pv] });
    let one6 = b.c64(1);
    let pi1 = b.bin(MBin::Add, pi, one6);
    b.jmp_arg(pl, vec![pi1]);
    b.switch(pd);
    b.ret(out);
    b.finish()
}

fn list_contains() -> MFunc {
    // (list, v) -> 1/0
    let mut b = B::new(LIST_CONTAINS, &[MTy::I64, MTy::I64], MTy::I64);
    let (list, v) = (0, 1);
    let n = b.load(list, 0);
    let data = b.load(list, 2);
    let i0 = b.c64(0);
    let __bp_hl = b.block(&[MTy::I64]); let hl = __bp_hl.0; let i = __bp_hl.1[0];
    let __bp_yes = b.block(&[]); let yes = __bp_yes.0;
    let __bp_no = b.block(&[]); let no = __bp_no.0;
    b.jmp_arg(hl, vec![i0]);
    b.switch(hl);
    let cond = b.cmp(MCmp::LtS, i, n);
    let __bp_body = b.block(&[]); let body = __bp_body.0;
    b.br_arg(cond, body, vec![], no, vec![]);
    b.switch(body);
    let x = b.load_idx(data, i);
    let eq = b.keyeq(x, v);
    let one = b.c64(1);
    let i1 = b.bin(MBin::Add, i, one);
    b.br_arg(eq, yes, vec![], hl, vec![i1]);
    b.switch(yes);
    let o1 = b.c64(1);
    b.ret(o1);
    b.switch(no);
    let z = b.c64(0);
    b.ret(z);
    b.finish()
}

fn list_indexof() -> MFunc {
    let mut b = B::new(LIST_INDEXOF, &[MTy::I64, MTy::I64], MTy::I64);
    let (list, v) = (0, 1);
    let n = b.load(list, 0);
    let data = b.load(list, 2);
    let i0 = b.c64(0);
    let __bp_hl = b.block(&[MTy::I64]); let hl = __bp_hl.0; let i = __bp_hl.1[0];
    let __bp_yes = b.block(&[]); let yes = __bp_yes.0;
    let __bp_no = b.block(&[]); let no = __bp_no.0;
    b.jmp_arg(hl, vec![i0]);
    b.switch(hl);
    let cond = b.cmp(MCmp::LtS, i, n);
    let __bp_body = b.block(&[]); let body = __bp_body.0;
    b.br_arg(cond, body, vec![], no, vec![]);
    b.switch(body);
    let x = b.load_idx(data, i);
    let eq = b.cmp(MCmp::Eq, x, v);
    let one = b.c64(1);
    let i1 = b.bin(MBin::Add, i, one);
    b.br_arg(eq, yes, vec![], hl, vec![i1]);
    b.switch(yes);
    b.ret(i);
    b.switch(no);
    let m1 = b.c64(-1);
    b.ret(m1);
    b.finish()
}

fn list_range() -> MFunc {
    // (start, end, step) -> list
    let mut b = B::new(LIST_RANGE, &[MTy::I64, MTy::I64, MTy::I64], MTy::I64);
    let (st, en, step) = (0, 1, 2);
    let out = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(out), callee: Callee::Direct(0), args: alloc::vec![] });
    let zero = b.c64(0);
    let pos = b.cmp(MCmp::GtS, step, zero);
    let __bp_pl = b.block(&[MTy::I64]); let pl = __bp_pl.0; let i = __bp_pl.1[0];
    let __bp_pbody = b.block(&[]); let pbody = __bp_pbody.0;
    let __bp_pd = b.block(&[]); let pd = __bp_pd.0;
    let __bp_nl = b.block(&[MTy::I64]); let nl = __bp_nl.0; let j = __bp_nl.1[0];
    let __bp_nbody = b.block(&[]); let nbody = __bp_nbody.0;
    let __bp_nd = b.block(&[]); let nd = __bp_nd.0;
    let __bp_done = b.block(&[]); let done = __bp_done.0;
    b.br_arg(pos, pl, vec![st], nl, vec![st]);
    b.switch(pl);
    let c = b.cmp(MCmp::LtS, i, en);
    b.br_arg(c, pbody, vec![], pd, vec![]);
    b.switch(pbody);
    let r = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(r), callee: Callee::Direct(1), args: alloc::vec![out, i] });
    let i1 = b.bin(MBin::Add, i, step);
    b.jmp_arg(pl, vec![i1]);
    b.switch(pd);
    b.jmp(done);
    b.switch(nl);
    let c2 = b.cmp(MCmp::GtS, j, en);
    b.br_arg(c2, nbody, vec![], nd, vec![]);
    b.switch(nbody);
    let r2 = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(r2), callee: Callee::Direct(1), args: alloc::vec![out, j] });
    let j1 = b.bin(MBin::Add, j, step);
    b.jmp_arg(nl, vec![j1]);
    b.switch(nd);
    b.jmp(done);
    b.switch(done);
    b.ret(out);
    b.finish()
}

fn list_enumerate() -> MFunc {
    // (list) -> list of pairs flattened [i0, v0, i1, v1, ...]
    let mut b = B::new(LIST_ENUMERATE, &[MTy::I64], MTy::I64);
    let list = 0;
    let n = b.load(list, 0);
    let data = b.load(list, 2);
    let out = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(out), callee: Callee::Direct(0), args: alloc::vec![] });
    let i0 = b.c64(0);
    let __bp_hl = b.block(&[MTy::I64]); let hl = __bp_hl.0; let i = __bp_hl.1[0];
    let __bp_cd = b.block(&[]); let cd = __bp_cd.0;
    b.jmp_arg(hl, vec![i0]);
    b.switch(hl);
    let cond = b.cmp(MCmp::LtS, i, n);
    let __bp_body = b.block(&[]); let body = __bp_body.0;
    b.br_arg(cond, body, vec![], cd, vec![]);
    b.switch(body);
    let v = b.load_idx(data, i);
    // pair = a fresh 2-element list [i, v]; append the pair to the result list.
    let pair = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(pair), callee: Callee::Direct(0), args: alloc::vec![] });
    let q1 = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(q1), callee: Callee::Direct(1), args: alloc::vec![pair, i] });
    let q2 = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(q2), callee: Callee::Direct(1), args: alloc::vec![pair, v] });
    let r1 = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(r1), callee: Callee::Direct(1), args: alloc::vec![out, pair] });
    let one = b.c64(1);
    let i1 = b.bin(MBin::Add, i, one);
    b.jmp_arg(hl, vec![i1]);
    b.switch(cd);
    b.ret(out);
    b.finish()
}

fn pow_fn() -> MFunc {
    // (base, exp) -> base**exp (integer, exp >= 0). Loop block carries (e, acc, cur).
    let mut b = B::new(POW, &[MTy::I64, MTy::I64], MTy::I64);
    let (base, exp) = (0, 1);
    let one = b.c64(1);
    let zero = b.c64(0);
    let __bp_hl = b.block(&[MTy::I64, MTy::I64, MTy::I64]); let hl = __bp_hl.0; let e = __bp_hl.1[0]; let acc = __bp_hl.1[1]; let cur = __bp_hl.1[2];
    let __bp_cd = b.block(&[MTy::I64]); let cd = __bp_cd.0; let r = __bp_cd.1[0];
    b.jmp_arg(hl, vec![exp, one, base]);
    b.switch(hl);
    let c = b.cmp(MCmp::GtS, e, zero);
    let __bp_body = b.block(&[]); let body = __bp_body.0;
    b.br_arg(c, body, vec![], cd, vec![acc]);
    b.switch(body);
    // acc' = (e&1) != 0 ? acc*cur : acc ; cur' = cur*cur ; e' = e >> 1
    let eand = b.bin(MBin::And, e, one);
    let odd = b.cmp(MCmp::Ne, eand, zero);
    let mul = b.bin(MBin::Mul, acc, cur);
    let acc2 = b.select64(odd, mul, acc);
    let cur2 = b.bin(MBin::Mul, cur, cur);
    let e2 = b.bin(MBin::ShrS, e, one);
    b.jmp_arg(hl, vec![e2, acc2, cur2]);
    b.switch(cd);
    let _ = r;
    b.ret(r);
    b.finish()
}

fn list_zip() -> MFunc {
    // (a, b) -> list of [ai, bi] pairs (nested), length min(len(a), len(b))
    let mut b = B::new(LIST_ZIP, &[MTy::I64, MTy::I64], MTy::I64);
    let (a, bl) = (0, 1);
    let na = b.load(a, 0);
    let nb = b.load(bl, 0);
    let lt = b.cmp(MCmp::LtS, na, nb);
    let n = b.select64(lt, na, nb);
    let out = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(out), callee: Callee::Direct(0), args: alloc::vec![] });
    let da = b.load(a, 2);
    let db = b.load(bl, 2);
    let i0 = b.c64(0);
    let __bp_hl = b.block(&[MTy::I64]); let hl = __bp_hl.0; let i = __bp_hl.1[0];
    let __bp_cd = b.block(&[]); let cd = __bp_cd.0;
    b.jmp_arg(hl, vec![i0]);
    b.switch(hl);
    let cond = b.cmp(MCmp::LtS, i, n);
    let __bp_body = b.block(&[]); let body = __bp_body.0;
    b.br_arg(cond, body, vec![], cd, vec![]);
    b.switch(body);
    let va = b.load_idx(da, i);
    let vb = b.load_idx(db, i);
    let pair = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(pair), callee: Callee::Direct(0), args: alloc::vec![] });
    let q1 = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(q1), callee: Callee::Direct(1), args: alloc::vec![pair, va] });
    let q2 = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(q2), callee: Callee::Direct(1), args: alloc::vec![pair, vb] });
    let r1 = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(r1), callee: Callee::Direct(1), args: alloc::vec![out, pair] });
    let one = b.c64(1);
    let i1 = b.bin(MBin::Add, i, one);
    b.jmp_arg(hl, vec![i1]);
    b.switch(cd);
    b.ret(out);
    b.finish()
}

fn coll_copy() -> MFunc {
    // (c) -> fresh copy: dict (tag -2) copies key/value pairs; list copies len words.
    let mut b = B::new(COLL_COPY, &[MTy::I64], MTy::I64);
    let c = 0;
    let isd = is_dict(&mut b, c);
    let __bp_dict_bb = b.block(&[]); let dict_bb = __bp_dict_bb.0;
    let __bp_list_bb = b.block(&[]); let list_bb = __bp_list_bb.0;
    b.br(isd, dict_bb, list_bb);
    // list: new list (id 0); loop push elements (list_push id 1)
    b.switch(list_bb);
    let n = b.load(c, 0);
    let data = b.load(c, 2);
    let out = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(out), callee: Callee::Direct(0), args: alloc::vec![] });
    let i0 = b.c64(0);
    let __bp_hl = b.block(&[MTy::I64]); let hl = __bp_hl.0; let i = __bp_hl.1[0];
    let __bp_cd = b.block(&[]); let cd = __bp_cd.0;
    b.jmp_arg(hl, vec![i0]);
    b.switch(hl);
    let cond = b.cmp(MCmp::LtS, i, n);
    let __bp_body = b.block(&[]); let body = __bp_body.0;
    b.br_arg(cond, body, vec![], cd, vec![]);
    b.switch(body);
    let v = b.load_idx(data, i);
    let r = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(r), callee: Callee::Direct(1), args: alloc::vec![out, v] });
    let one = b.c64(1);
    let i1 = b.bin(MBin::Add, i, one);
    b.jmp_arg(hl, vec![i1]);
    b.switch(cd);
    b.ret(out);
    // dict: new dict (dict_new is rel id ... appended after list block: its absolute id is fixed by
    // the linker) -> call through Rt::DictNew, which the linker rewrites to a direct call.
    b.switch(dict_bb);
    let nd = b.call_rt(Rt::DictNew, vec![]);
    let dn = b.load(c, 0);
    let dent = b.load(c, 1);
    let j0 = b.c64(0);
    let __bp_dl = b.block(&[MTy::I64]); let dl = __bp_dl.0; let j = __bp_dl.1[0];
    let __bp_dd = b.block(&[]); let dd = __bp_dd.0;
    b.jmp_arg(dl, vec![j0]);
    b.switch(dl);
    let dc = b.cmp(MCmp::LtS, j, dn);
    let __bp_db = b.block(&[]); let db = __bp_db.0;
    b.br_arg(dc, db, vec![], dd, vec![]);
    b.switch(db);
    let two = b.c64(2);
    let j2 = b.bin(MBin::Mul, j, two);
    let one_b = b.c64(1);
    let vpos = b.bin(MBin::Add, j2, one_b);
    let kk = b.load_idx(dent, j2);
    let vv = b.load_idx(dent, vpos);
    let ds = b.call_rt(Rt::DictSet, vec![nd, kk, vv]);
    let j3 = b.bin(MBin::Add, j, one_b);
    b.jmp_arg(dl, vec![j3]);
    b.switch(dd);
    b.ret(nd);
    b.finish()
}

// ---------------------------------------------------------------------------------------------
// extra collection / result helpers (linked on demand via Rt names)
// ---------------------------------------------------------------------------------------------


/// Helper: call the list block functions by *name* (resolved after linking via rt_name).
/// We emit Runtime calls here; link_rtlib rewrites them after assembling the whole rtlib.
fn list_new_call(b: &mut B) -> VReg {
    let d = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::ListNew), args: vec![] });
    d
}
fn list_push_call(b: &mut B, l: VReg, v: VReg) -> VReg {
    let d = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::ListPush), args: vec![l, v] });
    d
}
fn list_get_call(b: &mut B, l: VReg, i: VReg) -> VReg {
    let d = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::ListGet), args: vec![l, i] });
    d
}
fn dict_set_call(b: &mut B, d: VReg, k: VReg, v: VReg) -> VReg {
    let o = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(o), callee: Callee::Runtime(Rt::DictSet), args: vec![d, k, v] });
    o
}

/// `(d) -> list` keys of a dict (layout [count][entries][-2]).
fn dict_keys() -> MFunc {
    let mut b = B::new("__rt_dict_keys", &[MTy::I64], MTy::I64);
    let d = 0;
    let n = b.load(d, 0);
    let entries = b.load(d, 1);
    let out = list_new_call(&mut b);
    let i0 = b.c64(0);
    let __bp_hl = b.block(&[MTy::I64]); let hl = __bp_hl.0; let i = __bp_hl.1[0];
    let __bp_cd = b.block(&[]); let cd = __bp_cd.0;
    b.jmp_arg(hl, vec![i0]);
    b.switch(hl);
    let c = b.cmp(MCmp::LtS, i, n);
    let __bp_body = b.block(&[]); let body = __bp_body.0;
    b.br_arg(c, body, vec![], cd, vec![]);
    b.switch(body);
    let two = b.c64(2);
    let idx2 = b.bin(MBin::Mul, i, two);
    let k = b.load_idx(entries, idx2);
    let o = list_push_call(&mut b, out, k);
    let one = b.c64(1);
    let i1 = b.bin(MBin::Add, i, one);
    b.jmp_arg(hl, vec![i1]);
    b.switch(cd);
    b.ret(o);
    b.finish()
}

fn dict_values() -> MFunc {
    let mut b = B::new("__rt_dict_values", &[MTy::I64], MTy::I64);
    let d = 0;
    let n = b.load(d, 0);
    let entries = b.load(d, 1);
    let out = list_new_call(&mut b);
    let i0 = b.c64(0);
    let __bp_hl = b.block(&[MTy::I64]); let hl = __bp_hl.0; let i = __bp_hl.1[0];
    let __bp_cd = b.block(&[]); let cd = __bp_cd.0;
    b.jmp_arg(hl, vec![i0]);
    b.switch(hl);
    let c = b.cmp(MCmp::LtS, i, n);
    let __bp_body = b.block(&[]); let body = __bp_body.0;
    b.br_arg(c, body, vec![], cd, vec![]);
    b.switch(body);
    let two = b.c64(2);
    let idx2 = b.bin(MBin::Mul, i, two);
    let one = b.c64(1);
    let vpos = b.bin(MBin::Add, idx2, one);
    let v = b.load_idx(entries, vpos);
    let o = list_push_call(&mut b, out, v);
    let i1 = b.bin(MBin::Add, i, one);
    b.jmp_arg(hl, vec![i1]);
    b.switch(cd);
    b.ret(o);
    b.finish()
}

/// `(d, k, dflt) -> value` — setdefault: return existing value, else insert dflt and return it.
fn dict_set_default() -> MFunc {
    let mut b = B::new("__rt_dict_set_default", &[MTy::I64, MTy::I64, MTy::I64], MTy::I64);
    let (d, k, dflt) = (0, 1, 2);
    let n = b.load(d, 0);
    let entries = b.load(d, 1);
    let i0 = b.c64(0);
    let zero = b.c64(0);
    let __bp_hl = b.block(&[MTy::I64]); let hl = __bp_hl.0; let i = __bp_hl.1[0];
    let __bp_cd = b.block(&[MTy::I64]); let cd = __bp_cd.0; let res = __bp_cd.1[0];
    b.jmp_arg(hl, vec![i0]);
    b.switch(hl);
    let c = b.cmp(MCmp::LtS, i, n);
    let __bp_body = b.block(&[]); let body = __bp_body.0;
    b.br_arg(c, body, vec![], cd, vec![dflt]);
    b.switch(body);
    let two = b.c64(2);
    let idx2 = b.bin(MBin::Mul, i, two);
    let key = b.load_idx(entries, idx2);
    let eq = b.keyeq(key, k);
    let one = b.c64(1);
    let vpos = b.bin(MBin::Add, idx2, one);
    let v = b.load_idx(entries, vpos);
    let i1 = b.bin(MBin::Add, i, one);
    let __bp_f = b.block(&[]); let found = __bp_f.0;
    let __bp_n = b.block(&[]); let next = __bp_n.0;
    b.br_arg(eq, found, vec![], next, vec![]);
    b.switch(found);
    // return the existing value: jump to cd with it (we need to ret from cd)
    let __bp_ret_f = b.block(&[MTy::I64]); let rf = __bp_ret_f.0; let rfv = __bp_ret_f.1[0];
    b.jmp_arg(rf, vec![v]);
    b.switch(rf);
    b.ret(rfv);
    b.switch(next);
    b.jmp_arg(hl, vec![i1]);
    b.switch(cd);
    // not found: insert dflt
    let nd = dict_set_call(&mut b, d, k, dflt);
    b.ret(dflt);
    b.finish()
}

/// `(d, k) -> value` — pop: remove key, return its value (0 if absent).
fn dict_pop() -> MFunc {
    let mut b = B::new("__rt_dict_pop", &[MTy::I64, MTy::I64], MTy::I64);
    let (d, k) = (0, 1);
    // Scan for the value first, then remove the key and return the old value.
    let n = b.load(d, 0);
    let entries = b.load(d, 1);
    let i0 = b.c64(0);
    let zero = b.c64(0);
    let __bp_hl = b.block(&[MTy::I64]); let hl = __bp_hl.0; let i = __bp_hl.1[0];
    let __bp_cd = b.block(&[MTy::I64]); let cd = __bp_cd.0; let res = __bp_cd.1[0];
    b.jmp_arg(hl, vec![i0]);
    b.switch(hl);
    let c = b.cmp(MCmp::LtS, i, n);
    let __bp_body = b.block(&[]); let body = __bp_body.0;
    b.br_arg(c, body, vec![], cd, vec![zero]);
    b.switch(body);
    let two = b.c64(2);
    let idx2 = b.bin(MBin::Mul, i, two);
    let key = b.load_idx(entries, idx2);
    let eq = b.keyeq(key, k);
    let one = b.c64(1);
    let vpos = b.bin(MBin::Add, idx2, one);
    let v = b.load_idx(entries, vpos);
    let i1 = b.bin(MBin::Add, i, one);
    let __bp_f = b.block(&[]); let found = __bp_f.0;
    let __bp_n = b.block(&[]); let next = __bp_n.0;
    b.br_arg(eq, found, vec![], next, vec![]);
    b.switch(found);
    let rm2 = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(rm2), callee: Callee::Runtime(Rt::DictRemove), args: vec![d, k] });
    b.ret(v);
    b.switch(next);
    b.jmp_arg(hl, vec![i1]);
    b.switch(cd);
    b.ret(res);
    b.finish()
}

/// `(d, other) -> d` — copy all entries of `other` into `d`.
fn dict_merge() -> MFunc {
    let mut b = B::new("__rt_dict_merge", &[MTy::I64, MTy::I64], MTy::I64);
    let (d, other) = (0, 1);
    let n = b.load(other, 0);
    let entries = b.load(other, 1);
    let i0 = b.c64(0);
    let __bp_hl = b.block(&[MTy::I64]); let hl = __bp_hl.0; let i = __bp_hl.1[0];
    let __bp_cd = b.block(&[]); let cd = __bp_cd.0;
    b.jmp_arg(hl, vec![i0]);
    b.switch(hl);
    let c = b.cmp(MCmp::LtS, i, n);
    let __bp_body = b.block(&[]); let body = __bp_body.0;
    b.br_arg(c, body, vec![], cd, vec![]);
    b.switch(body);
    let two = b.c64(2);
    let idx2 = b.bin(MBin::Mul, i, two);
    let one = b.c64(1);
    let vpos = b.bin(MBin::Add, idx2, one);
    let k = b.load_idx(entries, idx2);
    let v = b.load_idx(entries, vpos);
    let _ = dict_set_call(&mut b, d, k, v);
    let i1 = b.bin(MBin::Add, i, one);
    b.jmp_arg(hl, vec![i1]);
    b.switch(cd);
    b.ret(d);
    b.finish()
}

/// `(list) -> value` — pop last (0 if empty).
fn list_pop() -> MFunc {
    let mut b = B::new("__rt_list_pop", &[MTy::I64], MTy::I64);
    let l = 0;
    let n = b.load(l, 0);
    let zero = b.c64(0);
    let empty = b.cmp(MCmp::LeS, n, zero);
    let __bp_e = b.block(&[]); let eb = __bp_e.0;
    let __bp_ne = b.block(&[]); let nb = __bp_ne.0;
    b.br(empty, eb, nb);
    b.switch(eb);
    b.ret(zero);
    b.switch(nb);
    let one = b.c64(1);
    let l1 = b.bin(MBin::Sub, n, one);
    let data = b.load(l, 2);
    let v = b.load_idx(data, l1);
    b.store(l, 0, l1);
    b.ret(v);
    b.finish()
}

/// `(list) -> new list` distinct preserving order.
fn list_distinct() -> MFunc {
    let mut b = B::new("__rt_list_distinct", &[MTy::I64], MTy::I64);
    let l = 0;
    let n = b.load(l, 0);
    let data = b.load(l, 2);
    let out = list_new_call(&mut b);
    let i0 = b.c64(0);
    let __bp_hl = b.block(&[MTy::I64]); let hl = __bp_hl.0; let i = __bp_hl.1[0];
    let __bp_cd = b.block(&[]); let cd = __bp_cd.0;
    b.jmp_arg(hl, vec![i0]);
    b.switch(hl);
    let c = b.cmp(MCmp::LtS, i, n);
    let __bp_body = b.block(&[]); let body = __bp_body.0;
    b.br_arg(c, body, vec![], cd, vec![]);
    b.switch(body);
    let v = b.load_idx(data, i);
    let has = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(has), callee: Callee::Runtime(Rt::ListContains), args: vec![out, v] });
    let zero = b.c64(0);
    let present = b.cmp(MCmp::Ne, has, zero);
    let __bp_p = b.block(&[]); let skip = __bp_p.0;
    let __bp_n = b.block(&[]); let pushb = __bp_n.0;
    b.br(present, skip, pushb);
    b.switch(pushb);
    let _ = list_push_call(&mut b, out, v);
    b.jmp(skip);
    b.switch(skip);
    let one = b.c64(1);
    let i1 = b.bin(MBin::Add, i, one);
    b.jmp_arg(hl, vec![i1]);
    b.switch(cd);
    b.ret(out);
    b.finish()
}

/// `(list, v) -> list` append if absent.
fn list_set_add() -> MFunc {
    let mut b = B::new("__rt_list_set_add", &[MTy::I64, MTy::I64], MTy::I64);
    let (l, v) = (0, 1);
    let has = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(has), callee: Callee::Runtime(Rt::ListContains), args: vec![l, v] });
    let zero = b.c64(0);
    let present = b.cmp(MCmp::Ne, has, zero);
    let __bp_p = b.block(&[]); let pb = __bp_p.0;
    let __bp_n = b.block(&[]); let nb = __bp_n.0;
    b.br(present, pb, nb);
    b.switch(pb);
    b.ret(l);
    b.switch(nb);
    let o = list_push_call(&mut b, l, v);
    b.ret(o);
    b.finish()
}

/// `(a, b) -> new list` union, distinct.
fn list_set_union() -> MFunc {
    let mut b = B::new("__rt_list_set_union", &[MTy::I64, MTy::I64], MTy::I64);
    let (a, o) = (0, 1);
    let da = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(da), callee: Callee::Runtime(Rt::ListDistinct), args: vec![a] });
    let nb = b.load(o, 0);
    let dob = b.load(o, 2);
    let i0 = b.c64(0);
    let __bp_hl = b.block(&[MTy::I64]); let hl = __bp_hl.0; let i = __bp_hl.1[0];
    let __bp_cd = b.block(&[MTy::I64]); let cd = __bp_cd.0; let res = __bp_cd.1[0];
    b.jmp_arg(hl, vec![i0]);
    b.switch(hl);
    let c = b.cmp(MCmp::LtS, i, nb);
    let __bp_body = b.block(&[]); let body = __bp_body.0;
    b.br_arg(c, body, vec![], cd, vec![da]);
    b.switch(body);
    let v = b.load_idx(dob, i);
    let nxt = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(nxt), callee: Callee::Runtime(Rt::ListSetAdd), args: vec![da, v] });
    let one = b.c64(1);
    let i1 = b.bin(MBin::Add, i, one);
    b.jmp_arg(hl, vec![i1]);
    b.switch(cd);
    let _ = res;
    b.ret(da);
    b.finish()
}

/// `(a, b) -> new list` intersection, distinct.
fn list_set_inter() -> MFunc {
    let mut b = B::new("__rt_list_set_inter", &[MTy::I64, MTy::I64], MTy::I64);
    let (a, o) = (0, 1);
    let n = b.load(a, 0);
    let data = b.load(a, 2);
    let out = list_new_call(&mut b);
    let i0 = b.c64(0);
    let __bp_hl = b.block(&[MTy::I64]); let hl = __bp_hl.0; let i = __bp_hl.1[0];
    let __bp_cd = b.block(&[]); let cd = __bp_cd.0;
    b.jmp_arg(hl, vec![i0]);
    b.switch(hl);
    let c = b.cmp(MCmp::LtS, i, n);
    let __bp_body = b.block(&[]); let body = __bp_body.0;
    b.br_arg(c, body, vec![], cd, vec![]);
    b.switch(body);
    let v = b.load_idx(data, i);
    let inb = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(inb), callee: Callee::Runtime(Rt::ListContains), args: vec![o, v] });
    let zero = b.c64(0);
    let hit = b.cmp(MCmp::Ne, inb, zero);
    let __bp_p = b.block(&[]); let pb = __bp_p.0;
    let __bp_n = b.block(&[]); let nb = __bp_n.0;
    b.br(hit, pb, nb);
    b.switch(pb);
    let _ = list_push_call(&mut b, out, v);
    b.jmp(nb);
    b.switch(nb);
    let one = b.c64(1);
    let i1 = b.bin(MBin::Add, i, one);
    b.jmp_arg(hl, vec![i1]);
    b.switch(cd);
    let d = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::ListDistinct), args: vec![out] });
    b.ret(d);
    b.finish()
}

/// `(a, b) -> new list` difference, distinct.
fn list_set_diff() -> MFunc {
    let mut b = B::new("__rt_list_set_diff", &[MTy::I64, MTy::I64], MTy::I64);
    let (a, ob) = (0, 1);
    let n = b.load(a, 0);
    let data = b.load(a, 2);
    let out = list_new_call(&mut b);
    let i0 = b.c64(0);
    let __bp_hl = b.block(&[MTy::I64]); let hl = __bp_hl.0; let i = __bp_hl.1[0];
    let __bp_cd = b.block(&[]); let cd = __bp_cd.0;
    b.jmp_arg(hl, vec![i0]);
    b.switch(hl);
    let c = b.cmp(MCmp::LtS, i, n);
    let __bp_body = b.block(&[]); let body = __bp_body.0;
    b.br_arg(c, body, vec![], cd, vec![]);
    b.switch(body);
    let v = b.load_idx(data, i);
    let inb = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(inb), callee: Callee::Runtime(Rt::ListContains), args: vec![ob, v] });
    let zero = b.c64(0);
    let absent = b.cmp(MCmp::Eq, inb, zero);
    let __bp_p = b.block(&[]); let pb = __bp_p.0;
    let __bp_n = b.block(&[]); let nb = __bp_n.0;
    b.br(absent, pb, nb);
    b.switch(pb);
    let _ = list_push_call(&mut b, out, v);
    b.jmp(nb);
    b.switch(nb);
    let one = b.c64(1);
    let i1 = b.bin(MBin::Add, i, one);
    b.jmp_arg(hl, vec![i1]);
    b.switch(cd);
    let d = b.reg(MTy::I64);
    b.emit(MInst::Call { dst: Some(d), callee: Callee::Runtime(Rt::ListDistinct), args: vec![out] });
    b.ret(d);
    b.finish()
}

/// `(list, v) -> count`
fn list_count() -> MFunc {
    // (list, v) -> number of equal elements.
    let mut b = B::new("__rt_list_count", &[MTy::I64, MTy::I64], MTy::I64);
    let (l, target) = (0, 1);
    let n = b.load(l, 0);
    let data = b.load(l, 2);
    let i0 = b.c64(0);
    let zero = b.c64(0);
    let __bp_hl = b.block(&[MTy::I64, MTy::I64]); let hl = __bp_hl.0; let i = __bp_hl.1[0]; let cnt = __bp_hl.1[1];
    let __bp_cd = b.block(&[MTy::I64]); let cd = __bp_cd.0; let res = __bp_cd.1[0];
    b.jmp_arg(hl, vec![i0, zero]);
    b.switch(hl);
    let c = b.cmp(MCmp::LtS, i, n);
    let __bp_body = b.block(&[]); let body = __bp_body.0;
    b.br_arg(c, body, vec![], cd, vec![cnt]);
    b.switch(body);
    let v = b.load_idx(data, i);
    let eq = b.keyeq(v, target);
    let one = b.c64(1);
    let inc = b.bin(MBin::Add, cnt, one);
    let cnt2 = b.select64(eq, inc, cnt);
    let i1 = b.bin(MBin::Add, i, one);
    b.jmp_arg(hl, vec![i1, cnt2]);
    b.switch(cd);
    b.ret(res);
    b.finish()
}

fn list_any() -> MFunc {
    let mut b = B::new("__rt_list_any", &[MTy::I64], MTy::I64);
    let l = 0;
    let n = b.load(l, 0);
    let data = b.load(l, 2);
    let i0 = b.c64(0);
    let zero = b.c64(0);
    let __bp_hl = b.block(&[MTy::I64, MTy::I64]); let hl = __bp_hl.0; let i = __bp_hl.1[0]; let acc = __bp_hl.1[1];
    let __bp_cd = b.block(&[MTy::I64]); let cd = __bp_cd.0; let res = __bp_cd.1[0];
    b.jmp_arg(hl, vec![i0, zero]);
    b.switch(hl);
    let c = b.cmp(MCmp::LtS, i, n);
    let __bp_body = b.block(&[]); let body = __bp_body.0;
    b.br_arg(c, body, vec![], cd, vec![acc]);
    b.switch(body);
    let v = b.load_idx(data, i);
    let nz = b.cmp(MCmp::Ne, v, zero);
    let one = b.c64(1);
    let nz64 = b.reg(MTy::I64);
    b.emit(MInst::Cast { dst: nz64, from: MTy::I8, to: MTy::I64, src: nz });
    let acc2 = b.bin(MBin::Or, acc, nz64);
    let i1 = b.bin(MBin::Add, i, one);
    b.jmp_arg(hl, vec![i1, acc2]);
    b.switch(cd);
    let _ = res;
    b.ret(acc);
    b.finish()
}

fn list_all() -> MFunc {
    let mut b = B::new("__rt_list_all", &[MTy::I64], MTy::I64);
    let l = 0;
    let n = b.load(l, 0);
    let data = b.load(l, 2);
    let i0 = b.c64(0);
    let zero = b.c64(0);
    let one = b.c64(1);
    let __bp_hl = b.block(&[MTy::I64, MTy::I64]); let hl = __bp_hl.0; let i = __bp_hl.1[0]; let acc = __bp_hl.1[1];
    let __bp_cd = b.block(&[MTy::I64]); let cd = __bp_cd.0; let res = __bp_cd.1[0];
    b.jmp_arg(hl, vec![i0, one]);
    b.switch(hl);
    let c = b.cmp(MCmp::LtS, i, n);
    let __bp_body = b.block(&[]); let body = __bp_body.0;
    b.br_arg(c, body, vec![], cd, vec![acc]);
    b.switch(body);
    let v = b.load_idx(data, i);
    let vnz = b.cmp(MCmp::Ne, v, zero);
    let accnz = b.cmp(MCmp::Ne, acc, zero);
    let both = b.bin8(MBin::And, vnz, accnz);
    let nacc = b.reg(MTy::I64);
    b.emit(MInst::Cast { dst: nacc, from: MTy::I8, to: MTy::I64, src: both });
    let i1 = b.bin(MBin::Add, i, one);
    b.jmp_arg(hl, vec![i1, nacc]);
    b.switch(cd);
    let _ = res;
    b.ret(acc);
    b.finish()
}

fn list_min() -> MFunc {
    let mut b = B::new("__rt_list_min", &[MTy::I64], MTy::I64);
    let l = 0;
    let n = b.load(l, 0);
    let data = b.load(l, 2);
    let i0 = b.c64(0);
    let zero = b.c64(0);
    let __bp_hl = b.block(&[MTy::I64, MTy::I64]); let hl = __bp_hl.0; let i = __bp_hl.1[0]; let acc = __bp_hl.1[1];
    let __bp_cd = b.block(&[MTy::I64]); let cd = __bp_cd.0; let res = __bp_cd.1[0];
    b.jmp_arg(hl, vec![i0, zero]);
    b.switch(hl);
    let c = b.cmp(MCmp::LtS, i, n);
    let __bp_body = b.block(&[]); let body = __bp_body.0;
    b.br_arg(c, body, vec![], cd, vec![acc]);
    b.switch(body);
    let v = b.load_idx(data, i);
    let is_first = b.cmp(MCmp::Eq, i, zero);
    let cv = b.keycmp(v, acc);
    let zc = b.c64(0);
    let lt = b.cmp(MCmp::LtS, cv, zc);
    let take = b.bin8(MBin::Or, is_first, lt);
    // select expects I8 cond; convert to I64 cond
    let cond64 = b.reg(MTy::I64);
    b.emit(MInst::Cast { dst: cond64, from: MTy::I8, to: MTy::I64, src: take });
    let c8 = b.cmp(MCmp::Ne, cond64, zero);
    let nacc = b.select64(c8, v, acc);
    let one = b.c64(1);
    let i1 = b.bin(MBin::Add, i, one);
    b.jmp_arg(hl, vec![i1, nacc]);
    b.switch(cd);
    // empty list => 0
    let nz = b.cmp(MCmp::GtS, n, zero);
    let out = b.select64(nz, res, zero);
    b.ret(out);
    b.finish()
}

fn list_max() -> MFunc {
    let mut b = B::new("__rt_list_max", &[MTy::I64], MTy::I64);
    let l = 0;
    let n = b.load(l, 0);
    let data = b.load(l, 2);
    let i0 = b.c64(0);
    let zero = b.c64(0);
    let __bp_hl = b.block(&[MTy::I64, MTy::I64]); let hl = __bp_hl.0; let i = __bp_hl.1[0]; let acc = __bp_hl.1[1];
    let __bp_cd = b.block(&[MTy::I64]); let cd = __bp_cd.0; let res = __bp_cd.1[0];
    b.jmp_arg(hl, vec![i0, zero]);
    b.switch(hl);
    let c = b.cmp(MCmp::LtS, i, n);
    let __bp_body = b.block(&[]); let body = __bp_body.0;
    b.br_arg(c, body, vec![], cd, vec![acc]);
    b.switch(body);
    let v = b.load_idx(data, i);
    let is_first = b.cmp(MCmp::Eq, i, zero);
    let cv = b.keycmp(v, acc);
    let zc = b.c64(0);
    let gt = b.cmp(MCmp::GtS, cv, zc);
    let take = b.bin8(MBin::Or, is_first, gt);
    let cond64 = b.reg(MTy::I64);
    b.emit(MInst::Cast { dst: cond64, from: MTy::I8, to: MTy::I64, src: take });
    let c8 = b.cmp(MCmp::Ne, cond64, zero);
    let nacc = b.select64(c8, v, acc);
    let one = b.c64(1);
    let i1 = b.bin(MBin::Add, i, one);
    b.jmp_arg(hl, vec![i1, nacc]);
    b.switch(cd);
    let nz = b.cmp(MCmp::GtS, n, zero);
    let out = b.select64(nz, res, zero);
    b.ret(out);
    b.finish()
}

/// `(r, tag, payload) -> block [tag][payload]`
fn res_new() -> MFunc {
    let mut b = B::new("__rt_res_new", &[MTy::I64, MTy::I64, MTy::I64], MTy::I64);
    let (_unused, tag, payload) = (0, 1, 2);
    let sz = b.c64(16);
    let h = b.call_rt(Rt::Alloc, vec![sz]);
    let one = b.c64(1);
    b.store(h, 0, tag);
    b.store_idx(h, one, payload);
    b.ret(h);
    b.finish()
}

fn list_lastindex() -> MFunc {
    // (list, v) -> last index of an equal element, or -1
    let mut b = B::new(LIST_LASTINDEX, &[MTy::I64, MTy::I64], MTy::I64);
    let (list, v) = (0, 1);
    let n = b.load(list, 0);
    let data = b.load(list, 2);
    let one0 = b.c64(1);
    let i0 = b.bin(MBin::Sub, n, one0);
    let neg1 = b.c64(-1);
    let __bp_hl = b.block(&[MTy::I64]); let hl = __bp_hl.0; let i = __bp_hl.1[0];
    let __bp_yes = b.block(&[]); let yes = __bp_yes.0;
    let __bp_no = b.block(&[]); let no = __bp_no.0;
    b.jmp_arg(hl, vec![i0]);
    b.switch(hl);
    let zero = b.c64(0);
    let cond = b.cmp(MCmp::GeS, i, zero);
    let __bp_body = b.block(&[]); let body = __bp_body.0;
    b.br_arg(cond, body, vec![], no, vec![]);
    b.switch(body);
    let x = b.load_idx(data, i);
    let eq = b.keyeq(x, v);
    let one = b.c64(1);
    let i1 = b.bin(MBin::Sub, i, one);
    b.br_arg(eq, yes, vec![], hl, vec![i1]);
    b.switch(yes);
    b.ret(i);
    b.switch(no);
    b.ret(neg1);
    b.finish()
}
