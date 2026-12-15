//! Shared IR provenance analysis used by EVERY backend (`easy-lang-backends/backend-common`).
//!
//! These are pure functions over `ssa::Program`/`Func` (no codegen, no target) that compute which
//! registers hold which runtime kind — strings, lists, dicts, records, str-lists, list-of-lists —
//! plus the program-wide `functions_returning_*` and field tables. A backend uses these to pick the
//! right codegen (print as text vs int, list concat vs int add, etc.).
//!
//! Extracted verbatim from `ssa_native` so the native backend and (later) the wasm backend share ONE
//! implementation instead of maintaining divergent copies.
#![allow(dead_code)]
use alloc::string::String;
use alloc::vec::Vec;
use alloc::format;
use alloc::collections::{BTreeMap, BTreeSet};
use easy_lang_ir::{Func, Inst, Term, BinOp, CollOp};
use easy_lang_ir::B;

pub fn global_dict_fields(all: &[Func]) -> alloc::collections::BTreeSet<alloc::string::String> {
    use easy_lang_ir::Inst;
    let mut fields: alloc::collections::BTreeSet<alloc::string::String> = alloc::collections::BTreeSet::new();
    loop {
        let mut changed = false;
        for f in all {
            let mut is_dict: alloc::collections::BTreeSet<u32> = alloc::collections::BTreeSet::new();
            for b in &f.blocks { for ins in &b.insts { match ins {
                Inst::CollOp(r, easy_lang_ir::CollOp::NewDict, _) | Inst::CollOp(r, easy_lang_ir::CollOp::DictSet, _) => { is_dict.insert(*r); }
                Inst::Copy(r, a) => { if is_dict.contains(a) { is_dict.insert(*r); } }
                Inst::FieldGet(r, _, name) | Inst::ObjGet(r, _, name) => { if fields.contains(name) { is_dict.insert(*r); } }
                _ => {} } } }
            for b in &f.blocks { for ins in &b.insts {
                if let Inst::FieldSet(_, _, name, v) | Inst::ObjSet(_, name, v) = ins {
                    if is_dict.contains(v) { if fields.insert(name.clone()) { changed = true; } }
                }
            } }
        }
        if !changed { break; }
    }
    fields
}

pub fn dict_regs(f: &Func, ret_dict: &alloc::collections::BTreeSet<u16>, gdfields: &alloc::collections::BTreeSet<alloc::string::String>) -> alloc::collections::BTreeSet<u32> {
    use easy_lang_ir::{CollOp, Inst, Term};
    let mut is_dict: alloc::collections::BTreeSet<u32> = alloc::collections::BTreeSet::new();
    // Registers known to hold a LIST OF DICTS (so `list_of_dict[i]` is a dict). Kept alongside
    // is_dict so `{1: [{2: 3}]}` -> `m[1]` (a list) -> `m[1][0]` (a dict) works.
    let mut lod: alloc::collections::BTreeSet<u32> = alloc::collections::BTreeSet::new();
    loop {
        let mut changed = false;
        let mut lod_seeds: alloc::vec::Vec<u32> = alloc::vec::Vec::new();
        let mut seeds: alloc::vec::Vec<u32> = alloc::vec::Vec::new();
        for b in &f.blocks {
            for ins in &b.insts {
                match ins {
                    Inst::CollOp(r, CollOp::NewDict, _) => seeds.push(*r),
                    Inst::Copy(r, a) => if is_dict.contains(a) { seeds.push(*r); },
                    Inst::CollOp(r, CollOp::DictSet, _) => seeds.push(*r),
                    Inst::Call(r, fi, _) => { if ret_dict.contains(fi) { seeds.push(*r); } }
                    // A field holding a dict: reading it yields a dict.
                    Inst::FieldGet(r, _, name) | Inst::ObjGet(r, _, name) => { if gdfields.contains(name) { seeds.push(*r); } }
                    // A DictGet whose source dict has DICT values yields a dict (`{"a":{"b":1}}`),
                    // so a chained `m[k1][k2]` resolves the inner lookup as a dict.
                    Inst::CollOp(r, CollOp::DictGet, a) => {
                        if let Some(d) = a.first() {
                            let dict_valued = b.insts.iter().any(|i| match i {
                                easy_lang_ir::Inst::CollOp(_, CollOp::DictSet, da) if da.first() == Some(d) => da.get(2).map(|vv| is_dict.contains(vv)).unwrap_or(false),
                                _ => false,
                            });
                            if dict_valued { seeds.push(*r); }
                        }
                    }
                    // Indexing a list-of-dicts yields a dict (`{1: [{2: 3}]}` -> `m[1][0]`).
                    Inst::CollOp(r, CollOp::ListGet, a) => {
                        if let Some(base) = a.first() { if lod.contains(base) { seeds.push(*r); } }
                    }
                    // A list LITERAL whose elements are all dicts is a list-of-dicts.
                    Inst::CollOp(r, CollOp::NewList, ba) => {
                        if !ba.is_empty() && ba.iter().all(|x| is_dict.contains(x)) { lod_seeds.push(*r); }
                    }
                    // A DictGet whose source dict's values are lists-of-dicts yields a list-of-dicts.
                    Inst::CollOp(r, CollOp::DictGet, a) => {
                        if let Some(d) = a.first() {
                            let vv_lod = f.blocks.iter().flat_map(|bb| bb.insts.iter()).any(|i| match i {
                                easy_lang_ir::Inst::CollOp(_, CollOp::DictSet, da) if da.first() == Some(d) => da.get(2).map(|vv| lod.contains(vv)).unwrap_or(false),
                                _ => false,
                            });
                            if vv_lod { lod_seeds.push(*r); }
                        }
                    }
                    _ => {}
                }
            }
            match &b.term {
                Term::Jmp(t, args) => { let tp=&f.blocks[*t as usize].params; for (p,a) in tp.iter().zip(args){ if is_dict.contains(a){seeds.push(*p);} } }
                Term::Br(_,t,ta,e,ea) => { let tp=&f.blocks[*t as usize].params; for (p,a) in tp.iter().zip(ta){ if is_dict.contains(a){seeds.push(*p);} } let ep=&f.blocks[*e as usize].params; for (p,a) in ep.iter().zip(ea){ if is_dict.contains(a){seeds.push(*p);} } }
                _ => {}
            }
        }
        for r in seeds { if is_dict.insert(r) { changed = true; } }
        for r in lod_seeds { if lod.insert(r) { changed = true; } }
        if !changed { break; }
    }
    is_dict
}

/// Runtime dict lookup: linear scan of [count@0][cap@8][k,v,pairs from 16]. Returns the value at
/// `key`, or `dflt` if absent. dict/key/dflt are cranelift Values.
/// Remove `key` from a native dict `[count@0][cap@8][k,v pairs from 16]` in place: find the key's
/// pair index, shift following pairs left by one, decrement count. No-op if absent.




/// Compute the set of registers that hold a LIST value at runtime, by a fixpoint over the function:
/// NewList/Concat define lists; Copy/Jmp/Br args propagate list-ness to the destination register/param;
/// Append returns its list; and the operands of Len/ListGet/DictGet/Append/Concat are lists.


/// Registers holding a list whose ELEMENTS are strings (e.g. the result of `split`). Propagated
/// through Copy/Jmp/Br so `p = s.split(..)` then `p[i]` (ListGet/DictGet) yields a string.
pub fn str_list_regs(f: &Func, str_set: &alloc::collections::BTreeSet<u32>) -> alloc::collections::BTreeSet<u32> {
    str_list_regs_p(f, str_set, &alloc::collections::BTreeSet::new())
}
pub fn str_list_regs_p(f: &Func, str_set: &alloc::collections::BTreeSet<u32>, ret_str_list: &alloc::collections::BTreeSet<u16>) -> alloc::collections::BTreeSet<u32> {
    str_list_regs_pp(f, str_set, ret_str_list, &alloc::collections::BTreeSet::new(), &alloc::collections::BTreeSet::new())
}
pub fn str_list_regs_pp(f: &Func, str_set: &alloc::collections::BTreeSet<u32>, ret_str_list: &alloc::collections::BTreeSet<u16>, str_list_params: &alloc::collections::BTreeSet<usize>, str_list_fields: &alloc::collections::BTreeSet<alloc::string::String>) -> alloc::collections::BTreeSet<u32> {
    use easy_lang_ir::{Inst, Term};
    let mut is_ls: alloc::collections::BTreeSet<u32> = alloc::collections::BTreeSet::new();
    // Seed entry parameters known to be string lists via call-site propagation (`show(xs: [str])`).
    if let Some(b0) = f.blocks.get(0) {
        for (pi, pr) in b0.params.iter().enumerate() { if str_list_params.contains(&pi) { is_ls.insert(*pr); } }
    }
    let mut clo_fn: alloc::collections::BTreeMap<u32, u16> = alloc::collections::BTreeMap::new();
    for b in &f.blocks { for ins in &b.insts { if let Inst::MakeClosure(r, fi, _) = ins { clo_fn.insert(*r, *fi); } } }
    loop {
        let mut changed = false;
        let mut seeds: alloc::vec::Vec<u32> = alloc::vec::Vec::new();
        for b in &f.blocks {
            for ins in &b.insts {
                match ins {
                    Inst::Builtin(r, easy_lang_ir::B::Split, _) => seeds.push(*r),
                    // `dict.keys()` of a STRING-keyed dict is a str-list. A dict is str-keyed if any
                    // DictSet(dict, k, _) stores a string key (k in str_set).
                    Inst::Builtin(r, easy_lang_ir::B::Keys, a) => {
                        if let Some(dict) = a.first() {
                            // A dict is string-keyed if a NewDict built it with string keys (even
                            // operand positions) OR a DictSet stored a string key.
                            let str_keyed = b.insts.iter().any(|i| match i {
                                // NewDict dest reg == dict; keys are the even operands (0,2,4,...).
                                easy_lang_ir::Inst::CollOp(dr, easy_lang_ir::CollOp::NewDict, da) if dr == dict => da.iter().step_by(2).any(|kk| str_set.contains(kk)),
                                // DictSet args are [dict, key, val]; the dictionary is operand 0 (NOT the
                                // result register). Compare the dict OPERAND, else the check never fires.
                                easy_lang_ir::Inst::CollOp(_, easy_lang_ir::CollOp::DictSet, da) if da.first() == Some(dict) => da.get(1).map(|kk| str_set.contains(kk)).unwrap_or(false),
                                _ => false,
                            });
                            if str_keyed { seeds.push(*r); }
                        }
                    }
                    Inst::Copy(r, a) => if is_ls.contains(a) { seeds.push(*r); },
                    // A list appended with a STRING element is a str-list: `NewList([])` + `Append(lst, str)`
                    // (covers `mutableListOf<str>().add("a")` and `xs.map { it.toString() }`, whose result
                    // list is built by a loop that Appends each string element). Append args are
                    // [list, elem]; if elem is a string (in str_set), the list is a str-list.
                    Inst::Builtin(_, easy_lang_ir::B::Append, a) => {
                        if a.len() >= 2 && str_set.contains(&a[1]) { seeds.push(a[0]); }
                    }
                    // A list cell that is the DESTINATION of an Append whose element is a str-list's
                    // element (propagate through nested builds) is covered by the rule above via str_set.
                    // Concatenating a str-list with a list of string literals yields a str-list.
                    Inst::Bin(r, BinOp::Add, a, b2) => {
                        let list_ok = |x: &u32| is_ls.contains(x) || b.insts.iter().any(|i| matches!(i,
                            easy_lang_ir::Inst::CollOp(d, easy_lang_ir::CollOp::NewList, args)
                                if d == x && !args.is_empty() && args.iter().all(|a| b.insts.iter().any(|j| matches!(j, easy_lang_ir::Inst::Str(k,_) if k==a)))));
                        if list_ok(a) || list_ok(b2) { seeds.push(*r); }
                    }
                    // List-preserving builtins: a str-list stays a str-list through sorted/reversed/
                    // distinct/etc. (element type is unchanged).
                    Inst::Builtin(r, easy_lang_ir::B::Sorted | easy_lang_ir::B::Reversed, a)
                        => { if let Some(x) = a.first() { if is_ls.contains(x) { seeds.push(*r); } } },
                    // A struct field read (`b.items`) is a str-list if that field was constructed with a
                    // str-list value anywhere (`Bag { items: [str] }`).
                    Inst::FieldGet(r, _, name) | Inst::ObjGet(r, _, name) => {
                        if str_list_fields.contains(name) { seeds.push(*r); }
                    }
                    // A call whose callee is known to return a str-list yields a str-list.
                    Inst::Call(r, fi, _) => { if ret_str_list.contains(fi) { seeds.push(*r); } }
                    // An indirect call of a closure whose target returns a str-list yields a str-list
                    // (`map { listOf(..) }`: the lambda returns `[str]`).
                    Inst::CallInd(r, f2, _) | Inst::CallInd2(r, f2, _, _) | Inst::Apply(r, f2, _) => {
                        if let Some(fi) = clo_fn.get(f2) { if ret_str_list.contains(fi) { seeds.push(*r); } }
                    }
                    // An element read from a list-of-str-lists is itself a str-list. The outer list is
                    // a "list of str-lists" if some `Append(outer, inner)` appended a str-list, or its
                    // NewList operands are all str-lists. (Covers `chunked`/`windowed`/`flatten` inner
                    // chunks: `x[0]` of `[[str]]` is a str-list.)
                    Inst::CollOp(r, easy_lang_ir::CollOp::ListGet, a) | Inst::CollOp(r, easy_lang_ir::CollOp::DictGet, a) => {
                        if let Some(base) = a.first() {
                            let outer_holds_str_lists = f.blocks.iter().flat_map(|bb| bb.insts.iter()).any(|i| match i {
                                easy_lang_ir::Inst::Builtin(_, easy_lang_ir::B::Append, aa) if aa.first() == Some(base) => aa.get(1).map(|e| is_ls.contains(e)).unwrap_or(false),
                                easy_lang_ir::Inst::CollOp(d, easy_lang_ir::CollOp::NewList, da) if d == base => !da.is_empty() && da.iter().all(|e| is_ls.contains(e)),
                                _ => false,
                            });
                            if outer_holds_str_lists { seeds.push(*r); }
                        }
                    }
                    // A str-list built by `map { listOf(..) }` etc.: list element produced by an Apply/
                    // CallInd returning a str-list is a str-list (handled when assigned in the loop).
                    // A list literal whose elements are all STRINGS (string constants OR values in
                    // str_set, e.g. `it.toString()` results) is a str-list.
                    Inst::CollOp(r, easy_lang_ir::CollOp::NewList, args)
                        if !args.is_empty() && args.iter().all(|a| str_set.contains(a)
                            || b.insts.iter().any(|i| matches!(i, Inst::Str(d, _) if d == a))) => seeds.push(*r),
                    _ => {}
                }
            }
            match &b.term {
                Term::Jmp(t, args) => { let tp=&f.blocks[*t as usize].params; for (p,a) in tp.iter().zip(args){ if is_ls.contains(a){ seeds.push(*p);} } }
                Term::Br(_,t,ta,e,ea) => { let tp=&f.blocks[*t as usize].params; for (p,a) in tp.iter().zip(ta){ if is_ls.contains(a){ seeds.push(*p);} } let ep=&f.blocks[*e as usize].params; for (p,a) in ep.iter().zip(ea){ if is_ls.contains(a){ seeds.push(*p);} } }
                _ => {}
            }
        }
        for r in seeds { if is_ls.insert(r) { changed = true; } }
        if !changed { break; }
    }
    is_ls
}

/// Compute the set of function indices whose `Ret` value is a string, by a program-wide fixpoint
/// (a call result is a string iff its callee returns a string). Seeds from the static type table and
/// string literals, then propagates through calls. Used so `print(f("x"))` prints a string.
/// Program-wide fixpoint: which (function index, parameter index) pairs receive a STRING argument.
/// A lifted lambda used as the closure of `map`/`filter`/... on a str-list receives the string
/// element as its parameter; typing that parameter as a string lets the lambda body treat it as
/// one (`it.length`, `it + "!"`, `it.upper()`), which the per-function str analysis cannot see.
/// Joint fixpoint for `(returns-string, string-parameter)` facts: they are mutually dependent — a
/// lambda returns a string only if its (string-typed) parameter is used in a string op, and a caller
/// only knows an arg is a string if the callee (e.g. an identity) returns one. Returns the set of
/// string-returning function indices and the map from function index to string-parameter indices.
pub fn functions_str_ret_and_params(all: &[Func]) -> (alloc::collections::BTreeSet<u16>, alloc::collections::BTreeMap<u16, alloc::collections::BTreeSet<usize>>, alloc::collections::BTreeSet<u16>, alloc::collections::BTreeMap<u16, alloc::collections::BTreeSet<usize>>, alloc::collections::BTreeSet<alloc::string::String>) {
    // `ret_str_list`: functions whose return value is a STRING LIST (`fun f() -> [str]`). Needed so
    // `f()` at the call site is treated as a str-list when printing/indexing its elements.
    // These facts form one joint fixpoint (all mutually dependent).
    let mut ret_str: alloc::collections::BTreeSet<u16> = alloc::collections::BTreeSet::new();
    let mut ret_str_list: alloc::collections::BTreeSet<u16> = alloc::collections::BTreeSet::new();
    let mut sp: alloc::collections::BTreeMap<u16, alloc::collections::BTreeSet<usize>> = alloc::collections::BTreeMap::new();
    let mut slp: alloc::collections::BTreeMap<u16, alloc::collections::BTreeSet<usize>> = alloc::collections::BTreeMap::new();
    let mut str_list_fields: alloc::collections::BTreeSet<alloc::string::String> = alloc::collections::BTreeSet::new();
    loop {
        let mut changed = false;
        for (fi_idx, f) in all.iter().enumerate() {
            // Per-function string registers, given the current param facts.
            let mut str_list_set: alloc::collections::BTreeSet<u32> = alloc::collections::BTreeSet::new();
            let mut str_set: alloc::collections::BTreeSet<u32> = alloc::collections::BTreeSet::new();
            let my_sp = sp.get(&(fi_idx as u16)).cloned().unwrap_or_default();
            let my_slp = slp.get(&(fi_idx as u16)).cloned().unwrap_or_default();
            for _ in 0..16 {
                let ss = str_regs_p(f, &ret_str, &str_list_set, &alloc::collections::BTreeMap::new(), &my_sp, true);
                let sl = str_list_regs_pp(f, &ss, &ret_str_list, &my_slp, &str_list_fields);
                let stable = ss == str_set && sl == str_list_set;
                str_set = ss; str_list_set = sl;
                if stable { break; }
            }
            // Record struct fields constructed with a str-list value (FieldSet/ObjSet or NewRec/NewObj).
            for b in &f.blocks { for ins in &b.insts {
                match ins {
                    easy_lang_ir::Inst::FieldSet(_, _, name, v) | easy_lang_ir::Inst::ObjSet(_, name, v) => {
                        if str_list_set.contains(v) { if str_list_fields.insert(name.clone()) { changed = true; } }
                    }
                    easy_lang_ir::Inst::NewRec(_, fields) => {
                        for (name, v) in fields { if str_list_set.contains(v) { if str_list_fields.insert(name.clone()) { changed = true; } } }
                    }
                    _ => {}
                }
            } }
            // Does this function return a string?
            let returns_str = f.blocks.iter().any(|b| if let easy_lang_ir::Term::Ret(r) = &b.term { str_set.contains(r) } else { false });
            if returns_str && ret_str.insert(fi_idx as u16) { changed = true; }
            // Does this function return a string list?
            let returns_str_list = f.blocks.iter().any(|b| if let easy_lang_ir::Term::Ret(r) = &b.term { str_list_set.contains(r) } else { false });
            if returns_str_list && ret_str_list.insert(fi_idx as u16) { changed = true; }
            // Propagate string-LIST arguments into direct callee parameters (`f(xs)` where xs is [str]).
            for b in &f.blocks { for ins in &b.insts {
                if let easy_lang_ir::Inst::Call(_, fi, args) = ins {
                    let tgt = *fi as u16;
                    for (pi, ar) in args.iter().enumerate() {
                        if str_list_set.contains(ar) { if slp.entry(tgt).or_default().insert(pi) { changed = true; } }
                    }
                }
            }}
            // Propagate string-typed arguments into closure parameters.
            let mut clo_fn: alloc::collections::BTreeMap<u32, u16> = alloc::collections::BTreeMap::new();
            for b in &f.blocks { for ins in &b.insts { if let easy_lang_ir::Inst::MakeClosure(r, fi, _) = ins { clo_fn.insert(*r, *fi); } } }
            for b in &f.blocks {
                for ins in &b.insts {
                    let (tgt, args): (Option<u16>, alloc::vec::Vec<u32>) = match ins {
                        easy_lang_ir::Inst::CallInd(_, f2, a) => (clo_fn.get(f2).copied(), alloc::vec![*a]),
                        easy_lang_ir::Inst::CallInd2(_, f2, a, b2) => (clo_fn.get(f2).copied(), alloc::vec![*a, *b2]),
                        easy_lang_ir::Inst::Apply(_, f2, a) => (clo_fn.get(f2).copied(), a.clone()),
                        _ => continue,
                    };
                    if let Some(t) = tgt {
                        let nparams = all.get(t as usize).and_then(|tf| tf.blocks.get(0)).map(|b| b.params.len()).unwrap_or(0);
                        let base = nparams.saturating_sub(args.len());
                        for (k, ar) in args.iter().enumerate() {
                            if str_set.contains(ar) {
                                let pi = base + k;
                                if sp.entry(t).or_default().insert(pi) { changed = true; }
                            }
                        }
                    }
                }
            }
        }
        if !changed { break; }
    }
    (ret_str, sp, ret_str_list, slp, str_list_fields)
}

/// Set of function indices whose `Ret` value is a list (fixpoint; a call result is a list iff its
/// callee returns a list). Lets `print(f(...))` render a returned list, not its raw handle.
pub fn functions_returning_dict(all: &[Func]) -> alloc::collections::BTreeSet<u16> {
    let mut ret_dict: alloc::collections::BTreeSet<u16> = alloc::collections::BTreeSet::new();
    loop {
        let mut changed = false;
        for (i, f) in all.iter().enumerate() {
            let ds = dict_regs(f, &ret_dict, &alloc::collections::BTreeSet::new());
            let returns_dict = f.blocks.iter().any(|b| if let easy_lang_ir::Term::Ret(r) = &b.term { ds.contains(r) } else { false });
            if returns_dict && ret_dict.insert(i as u16) { changed = true; }
        }
        if !changed { break; }
    }
    ret_dict
}

pub fn functions_returning_list(all: &[Func]) -> alloc::collections::BTreeSet<u16> {
    let mut ret_list: alloc::collections::BTreeSet<u16> = alloc::collections::BTreeSet::new();
    loop {
        let mut changed = false;
        for (i, f) in all.iter().enumerate() {
            let ls = list_regs(f, &ret_list, &alloc::collections::BTreeSet::new());
            let returns_list = f.blocks.iter().any(|b| if let easy_lang_ir::Term::Ret(r) = &b.term { ls.contains(r) } else { false });
            if returns_list && ret_list.insert(i as u16) { changed = true; }
        }
        if !changed { break; }
    }
    ret_list
}

pub fn str_regs(f: &Func, ret_str: &alloc::collections::BTreeSet<u16>, str_lists: &alloc::collections::BTreeSet<u32>, ret_param: &alloc::collections::BTreeMap<u16, Option<usize>>) -> alloc::collections::BTreeSet<u32> {
    str_regs_p(f, ret_str, str_lists, ret_param, &alloc::collections::BTreeSet::new(), true)
}

/// Like `str_regs`, but also seeds entry parameters at the given indices as strings. Used so a
/// lifted lambda parameter that receives a string element (e.g. `xs.filter { it.length > 2 }` where
/// xs is a str-list) is typed as a string inside the lambda body.
pub fn str_regs_p(f: &Func, ret_str: &alloc::collections::BTreeSet<u16>, str_lists: &alloc::collections::BTreeSet<u32>, ret_param: &alloc::collections::BTreeMap<u16, Option<usize>>, str_params: &alloc::collections::BTreeSet<usize>, index_str_yields_str: bool) -> alloc::collections::BTreeSet<u32> {
    use easy_lang_ir::{Inst, Term};
    let mut is_str: alloc::collections::BTreeSet<u32> = alloc::collections::BTreeSet::new();
    // Seed from the static register type table: any reg statically typed Str is a string (covers
    // function parameters and call results, which the provenance-only rules below did not).
    for (i, t) in f.types.iter().enumerate() { if matches!(t, easy_lang_ir::Ty::Str) { is_str.insert(i as u32); } }
    // Seed entry parameters known to be strings via call-site propagation.
    if let Some(b0) = f.blocks.get(0) {
        for (pi, pr) in b0.params.iter().enumerate() { if str_params.contains(&pi) { is_str.insert(*pr); } }
    }
    // Map closure-value registers to their static target function index (from MakeClosure), so an
    // indirect call's result type can be resolved: `xs.map { it.toString() }` appends the lambda's
    // return value, produced by a CallInd; if that lambda returns a string, the element is a string.
    let mut clo_fn: alloc::collections::BTreeMap<u32, u16> = alloc::collections::BTreeMap::new();
    for b in &f.blocks { for ins in &b.insts {
        if let Inst::MakeClosure(r, fi, _) = ins { clo_fn.insert(*r, *fi); }
    }}
    loop {
        let mut changed = false;
        let mut seeds: alloc::vec::Vec<u32> = alloc::vec::Vec::new();
        for b in &f.blocks {
            for ins in &b.insts {
                match ins {
                    Inst::Str(r, _) => seeds.push(*r),
                    // Indirect call of a closure whose target returns a string yields a string.
                    Inst::CallInd(r, f2, _) | Inst::CallInd2(r, f2, _, _) => {
                        if let Some(fi) = clo_fn.get(f2) { if ret_str.contains(fi) { seeds.push(*r); } }
                    }
                    Inst::Apply(r, f2, _) => {
                        if let Some(fi) = clo_fn.get(f2) { if ret_str.contains(fi) { seeds.push(*r); } }
                    }
                    Inst::CollOp(r, easy_lang_ir::CollOp::ListGet, a) | Inst::CollOp(r, easy_lang_ir::CollOp::DictGet, a) => {
                        if let Some(x)=a.first() {
                            // element of a str-list, OR a value read from a STR-valued dict.
                            let str_valued = b.insts.iter().any(|i| match i {
                                easy_lang_ir::Inst::CollOp(_, easy_lang_ir::CollOp::DictSet, da) if da.first() == Some(x) => da.get(2).map(|vv| is_str.contains(vv)).unwrap_or(false),
                                _ => false,
                            });
                            // A string receiver indexed (`s[i]`) yields a one-character string.
                            if str_lists.contains(x) || str_valued || (index_str_yields_str && is_str.contains(x)) { seeds.push(*r); }
                        }
                    },
                    // A string slice (substring) of a string is a string.
                    Inst::CollOp(r, easy_lang_ir::CollOp::Slice, a) => { if let Some(x)=a.first() { if is_str.contains(x) { seeds.push(*r); } } },
                    // recv messages render as a packed "tag=val" / "none" string.
                    Inst::RecvTag(r, _) | Inst::RecvAny(r) => seeds.push(*r),
                    Inst::Copy(r, a) => if is_str.contains(a) { seeds.push(*r); },
                    Inst::Call(r, fi, args) => {
                        if ret_str.contains(fi) { seeds.push(*r); }
                        // A generic passthrough (`id<T>(x:T)->T` returns x) is a string when the
                        // returned parameter's argument is a string.
                        else if let Some(Some(pi)) = ret_param.get(fi) { if let Some(ar) = args.get(*pi) { if is_str.contains(ar) { seeds.push(*r); } } }
                    }
                    Inst::Bin(r, BinOp::Add, a, b2) => if is_str.contains(a) && is_str.contains(b2) { seeds.push(*r); },
                    // A ref-cell written with a string (`RefSet(cell, str)`) yields a string on read.
                    Inst::RefGet(r, cell) => {
                        // Scan ALL blocks: the cell may be initialised (RefNew) or written (RefSet)
                        // in a different block than the one containing this read.
                        let holds_str = f.blocks.iter().flat_map(|bb| bb.insts.iter()).any(|i| match i {
                            Inst::RefSet(c, v) => c == cell && is_str.contains(v),
                            Inst::RefNew(c, init) => c == cell && is_str.contains(init),
                            _ => false,
                        });
                        if holds_str { seeds.push(*r); }
                    }
                    Inst::Builtin(r, easy_lang_ir::B::Upper | easy_lang_ir::B::Lower | easy_lang_ir::B::Strip | easy_lang_ir::B::Replace, a) => if let Some(x)=a.first() { if is_str.contains(x) { seeds.push(*r); } },
                    // B::Str (value -> string) ALWAYS yields a packed string, regardless of input.
                    Inst::Builtin(r, easy_lang_ir::B::Str, _) => seeds.push(*r),
                    // join(sep, list) / concat builtins produce a packed string.
                    Inst::Builtin(r, easy_lang_ir::B::Join, _) => seeds.push(*r),
                    Inst::Builtin(r, easy_lang_ir::B::StrToInt, _) => {}
                    _ => {}
                }
            }
            match &b.term {
                Term::Jmp(t, args) => { let tp=&f.blocks[*t as usize].params; for (p,a) in tp.iter().zip(args){ if is_str.contains(a){ seeds.push(*p);} } }
                Term::Br(_,t,ta,e,ea) => { let tp=&f.blocks[*t as usize].params; for (p,a) in tp.iter().zip(ta){ if is_str.contains(a){ seeds.push(*p);} } let ep=&f.blocks[*e as usize].params; for (p,a) in ep.iter().zip(ea){ if is_str.contains(a){ seeds.push(*p);} } }
                _ => {}
            }
        }
        for r in seeds { if is_str.insert(r) { changed = true; } }
        if !changed { break; }
    }
    is_str
}

/// Program-wide: field names that receive a list value in any function (a FieldSet/ObjSet of a list).
/// Lets a struct returned from one function print its list field in another (cross-function).
pub fn global_list_fields(all: &[Func]) -> alloc::collections::BTreeSet<alloc::string::String> {
    use easy_lang_ir::Inst;
    let mut fields: alloc::collections::BTreeSet<alloc::string::String> = alloc::collections::BTreeSet::new();
    loop {
        let mut changed = false;
        for f in all {
            let mut is_list: alloc::collections::BTreeSet<u32> = alloc::collections::BTreeSet::new();
            for b in &f.blocks { for ins in &b.insts { match ins {
                Inst::CollOp(r, easy_lang_ir::CollOp::NewList, _) | Inst::CollOp(r, easy_lang_ir::CollOp::Concat, _) => { is_list.insert(*r); }
                Inst::Builtin(r, easy_lang_ir::B::Split, _) => { is_list.insert(*r); }
                Inst::Copy(r, a) => { if is_list.contains(a) { is_list.insert(*r); } }
                Inst::FieldGet(r, _, name) | Inst::ObjGet(r, _, name) => { if fields.contains(name) { is_list.insert(*r); } }
                _ => {} } } }
            for b in &f.blocks { for ins in &b.insts {
                if let Inst::FieldSet(_, _, name, v) | Inst::ObjSet(_, name, v) = ins {
                    if is_list.contains(v) { if fields.insert(name.clone()) { changed = true; } }
                }
            } }
        }
        if !changed { break; }
    }
    fields
}

pub fn list_regs(f: &Func, ret_list: &alloc::collections::BTreeSet<u16>, global_list_fields: &alloc::collections::BTreeSet<alloc::string::String>) -> alloc::collections::BTreeSet<u32> {
    use easy_lang_ir::{CollOp, Inst, Term};
    let mut is_list: alloc::collections::BTreeSet<u32> = alloc::collections::BTreeSet::new();
    // Field names that hold a list (from any FieldSet/ObjSet of a list value); a FieldGet/ObjGet of
    // such a name yields a list, so `print(p.xs)` where `xs` is a list field renders the list.
    let mut list_fields: alloc::collections::BTreeSet<alloc::string::String> = global_list_fields.clone();
    loop {
        let mut changed = false;
        let mut seeds: alloc::vec::Vec<u32> = alloc::vec::Vec::new();
        for b in &f.blocks {
            for ins in &b.insts {
                match ins {
                    Inst::CollOp(r, CollOp::NewList, _) | Inst::CollOp(r, CollOp::Concat, _) => seeds.push(*r),
                    // `a + b` of two lists concatenates into a fresh list (BinOp::Add).
                    Inst::Bin(r, BinOp::Add, a, b2) => { if is_list.contains(a) && is_list.contains(b2) { seeds.push(*r); } }
                    Inst::Copy(r, a) => if is_list.contains(a) { seeds.push(*r); },
                    // A ListGet/DictGet yields a list ONLY when the base is itself a list-of-lists.
                    // (For a flat list the element is a scalar/str; marking it a list made Print
                    // render the element via the list path -> empty.) The base `*x` is a list-of-lists
                    // if it was a NewList built from list operands (see lol_set); we approximate that
                    // here by requiring the base to already be in `is_list` AND a NewList-of-lists,
                    // which is handled by the separate lol_set analysis. So DO NOT seed the element
                    // as a list here.
                    Inst::Builtin(r, easy_lang_ir::B::Append, a) => { if let Some(x) = a.first() { seeds.push(*x); } seeds.push(*r); }
                    Inst::Builtin(r, easy_lang_ir::B::Split, _) => seeds.push(*r),
                    Inst::Call(r, fi, _) => { if ret_list.contains(fi) { seeds.push(*r); } }
                    // Field-set with a list value marks the field as list-valued.
                    Inst::FieldSet(_, _, name, v) | Inst::ObjSet(_, name, v) => { if is_list.contains(v) { if list_fields.insert(name.clone()) { changed = true; } } }
                    // Field-get of a list-valued field yields a list.
                    Inst::FieldGet(r, _, name) | Inst::ObjGet(r, _, name) => { if list_fields.contains(name) { seeds.push(*r); } }
                    _ => {}
                }
            }
            match &b.term {
                Term::Jmp(t, args) => {
                    let tp = &f.blocks[*t as usize].params;
                    for (p, a) in tp.iter().zip(args) { if is_list.contains(a) { seeds.push(*p); } }
                }
                Term::Br(_, t, ta, e, ea) => {
                    let tp = &f.blocks[*t as usize].params;
                    for (p, a) in tp.iter().zip(ta) { if is_list.contains(a) { seeds.push(*p); } }
                    let ep = &f.blocks[*e as usize].params;
                    for (p, a) in ep.iter().zip(ea) { if is_list.contains(a) { seeds.push(*p); } }
                }
                _ => {}
            }
        }
        for r in seeds { if is_list.insert(r) { changed = true; } }
        if !changed { break; }
    }
    is_list
}


/// Which registers hold a CELL (RefNew) wrapping a record (NewRec), and that record's field names.
/// Covers the struct-value pattern `NewRec(r1,..); RefNew(r2, r1)` used by value-semantics structs.
pub fn build_rec_slot(f: &Func, ret_rec: &alloc::collections::BTreeMap<u16, (alloc::vec::Vec<alloc::string::String>, bool)>) -> alloc::collections::BTreeMap<u32, (alloc::vec::Vec<alloc::string::String>, bool)> {
    use easy_lang_ir::Inst;
    let mut rec_of: alloc::collections::BTreeMap<u32, (alloc::vec::Vec<alloc::string::String>, bool)> = alloc::collections::BTreeMap::new();
    for b in &f.blocks {
        for ins in &b.insts {
            match ins {
                Inst::NewRec(r, fields) => { rec_of.insert(*r, (fields.iter().map(|(n, _)| n.clone()).collect(), false)); }
                Inst::Copy(r, a) => { if let Some(v) = rec_of.get(a).cloned() { rec_of.insert(*r, v); } }
                Inst::RefNew(r, init) => { if let Some((names, _)) = rec_of.get(init).cloned() { rec_of.insert(*r, (names, true)); } }
                Inst::Call(r, fi, _) => { if let Some(v) = ret_rec.get(fi) { rec_of.insert(*r, v.clone()); } }
                _ => {}
            }
        }
    }
    rec_of
}

/// Functions whose `Ret` value is a rec-cell (a struct value), with the record's field names.
pub fn functions_returning_rec(all: &[Func]) -> alloc::collections::BTreeMap<u16, (alloc::vec::Vec<alloc::string::String>, bool)> {
    let mut ret_rec: alloc::collections::BTreeMap<u16, (alloc::vec::Vec<alloc::string::String>, bool)> = alloc::collections::BTreeMap::new();
    loop {
        let mut changed = false;
        for (i, f) in all.iter().enumerate() {
            let rec_of = build_rec_slot(f, &ret_rec);
            for b in &f.blocks {
                if let easy_lang_ir::Term::Ret(r) = &b.term {
                    if let Some(v) = rec_of.get(r) {
                        if !ret_rec.contains_key(&(i as u16)) { ret_rec.insert(i as u16, v.clone()); changed = true; }
                    }
                }
            }
        }
        if !changed { break; }
    }
    ret_rec
}

/// Print a struct value: `reg` is a cell whose slot holds a record base pointer; the record stores
/// each field at `base + field_index[name]*8`. Renders `{f: v, ...}` + newline in field order.




/// Registers holding a LIST-OF-LISTS: a `NewList` whose element operands are themselves lists.
/// Used so `print([[1,2],[3]])` recurses into each inner list instead of printing raw pointers.
pub fn list_of_list_regs(f: &Func, list_set: &alloc::collections::BTreeSet<u32>) -> alloc::collections::BTreeSet<u32> {
    use easy_lang_ir::Inst;
    let mut out: alloc::collections::BTreeSet<u32> = alloc::collections::BTreeSet::new();
    for b in &f.blocks {
        for ins in &b.insts {
            match ins {
                Inst::CollOp(r, easy_lang_ir::CollOp::NewList, operands) => {
                    if !operands.is_empty() && operands.iter().all(|x| list_set.contains(x)) {
                        out.insert(*r);
                    }
                }
                // A list that has a LIST appended to it (e.g. chunked/windowed building [[T]] by
                // appending group lists to an initially-empty container) holds lists -> print as
                // a list-of-lists (recursively) rather than element pointers.
                Inst::Builtin(_, easy_lang_ir::B::Append, a) => {
                    if a.len() == 2 && list_set.contains(&a[1]) { out.insert(a[0]); }
                }
                _ => {}
            }
        }
    }
    out
}


/// Registers holding a list produced by a list-returning BUILTIN (Sorted/Keys/Values/Reversed/
/// Enumerate/Split). These carry a real list pointer; using a PRINT-ONLY set (distinct from
/// list_regs, which drives Bin-Add etc.) lets `print(m.keys())` render without disturbing element
/// access/other semantics.
pub fn builtin_list_regs(f: &Func, list_set: &alloc::collections::BTreeSet<u32>) -> alloc::collections::BTreeSet<u32> {
    use easy_lang_ir::Inst;
    let mut out: alloc::collections::BTreeSet<u32> = alloc::collections::BTreeSet::new();
    let mut changed = true;
    while changed {
        changed = false;
        for b in &f.blocks {
            for ins in &b.insts {
                let add = match ins {
                    Inst::Builtin(r, easy_lang_ir::B::Sorted | easy_lang_ir::B::Reversed | easy_lang_ir::B::Enumerate
                        | easy_lang_ir::B::Keys | easy_lang_ir::B::Values | easy_lang_ir::B::Split | easy_lang_ir::B::SetNew, _) => { if out.insert(*r) { true } else { false } }
                    Inst::Copy(r, a) => { if out.contains(a) { if out.insert(*r) { true } else { false } } else { false } }
                    // A ref-cell read yields a list when the cell was initialised/written with a list
                    // (e.g. `partition(..).first` boxes its result in a nullable ref-cell).
                    Inst::RefGet(r, cell) => {
                        let holds_list = f.blocks.iter().flat_map(|bb| bb.insts.iter()).any(|i| match i {
                            Inst::RefSet(c, v) => c == cell && (out.contains(v) || list_set.contains(v)),
                            Inst::RefNew(c, init) => c == cell && (out.contains(init) || list_set.contains(init)),
                            _ => false,
                        });
                        if holds_list { out.insert(*r); true } else { false }
                    }
                    // `is_lol(base)[i]` is itself a list (e.g. `partition(..).first`): if `base` was
                    // built by NewList whose elements are all lists, the ListGet result is a list.
                    Inst::CollOp(r, easy_lang_ir::CollOp::ListGet, a) => {
                        if let Some(base) = a.first() {
                            // Scan ALL blocks: the NewList building `base` may live in another block.
                            let base_is_lol = f.blocks.iter().flat_map(|bb| bb.insts.iter()).any(|i| match i {
                                easy_lang_ir::Inst::CollOp(br, easy_lang_ir::CollOp::NewList, ba) if br == base => !ba.is_empty() && ba.iter().all(|x| list_set.contains(x)),
                                _ => false,
                            });
                            if base_is_lol { out.insert(*r); true } else { false }
                        } else { false }
                    }
                    Inst::Call(r, fi, _) => { if out.contains(&(*fi as u32)) { false } else { false } } // (calls handled via ret_list)
                    // A DictGet of a dict whose VALUES are lists yields a list (`m[1]` where m is
                    // {Int:[Int]}). Mark it for printing.
                    Inst::CollOp(r, easy_lang_ir::CollOp::DictGet, a) => {
                        if let Some(dict) = a.first() {
                            let has_list_val = b.insts.iter().any(|i| match i {
                                easy_lang_ir::Inst::CollOp(dr, easy_lang_ir::CollOp::NewDict, da) if dr == dict => da.iter().skip(1).step_by(2).any(|v| out.contains(v) || list_set.contains(v)),
                                // dict built via NewDict([]) + DictSet(dict, k, listval): the dict is
                                // DictSet's FIRST operand (its result reg is a fresh value).
                                easy_lang_ir::Inst::CollOp(_, easy_lang_ir::CollOp::DictSet, da) if da.first() == Some(dict) => da.get(2).map(|v| out.contains(v) || list_set.contains(v)).unwrap_or(false),
                                _ => false,
                            });
                            if has_list_val { out.insert(*r) } else { false }
                        } else { false }
                    }
                    _ => false,
                };
                let _ = add;
            }
        }
    }
    out
}


/// Registers known to hold a LIST OF RECORDS (each element is a record base pointer):
/// a NewList whose elements are all records, or an empty NewList that only ever has record values
/// appended to it (the typical `xs.map { Pair(..) }` / `zip` shape).
pub fn list_of_rec_regs(f: &Func, rec_slot: &alloc::collections::BTreeMap<u32, (alloc::vec::Vec<alloc::string::String>, bool)>) -> alloc::collections::BTreeSet<u32> {
    use easy_lang_ir::Inst;
    let mut out: alloc::collections::BTreeSet<u32> = alloc::collections::BTreeSet::new();
    let mut changed = true;
    while changed {
        changed = false;
        for b in &f.blocks {
            for ins in &b.insts {
                match ins {
                    Inst::CollOp(r, easy_lang_ir::CollOp::NewList, ba) => {
                        if !ba.is_empty() && ba.iter().all(|x| rec_slot.contains_key(x)) {
                            if out.insert(*r) { changed = true; }
                        }
                    }
                    Inst::Builtin(_, easy_lang_ir::B::Append, a) if a.len() == 2 => {
                        // Appending a RECORD into a list marks that list as a list-of-records.
                        if rec_slot.contains_key(&a[1]) && out.insert(a[0]) { changed = true; }
                    }
                    Inst::Copy(r, a) => { if out.contains(a) && out.insert(*r) { changed = true; } }
                    _ => {}
                }
            }
        }
    }
    out
}
