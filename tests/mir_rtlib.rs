//! Differential test of the MIR-written runtime library (lists/dicts) against the HIR
//! interpreter: verify the linked MIR program (including rtlib functions), run it on the MIR
//! interpreter, and compare.
use easy_lang_ir::*;

fn check(label: &str, p: &Program) -> Vec<String> {
    let h = easy_lang_runtime::Interp::run_program(p).expect("hir");
    assert!(!h.is_empty());
    let m = easy_lang_mir::lower_program(p).expect("lower");
    easy_lang_mir::verify_program(&m).expect("verify");
    let mut it = easy_lang_mir::interp::Interp::new(&m);
    let out = it.run(&m).expect("mir interp");
    assert_eq!(out, h, "MIR rtlib mismatch for {label}");
    out
}

#[test]
fn rtlib_list_push_get_len() {
    // l = new_list(1,2,3); print(len(l)); print(l[1]); l[1] = 9; print(l[1])
    let mut f = FnBuilder::new("main", &[]);
    let a = f.const_i64(1);
    let b = f.const_i64(2);
    let c = f.const_i64(3);
    let l = f.coll_op(CollOp::NewList, &[a, b, c]);
    let n = f.coll_op(CollOp::Len, &[l]);
    f.print(n);
    let idx = f.const_i64(1);
    let v = f.coll_op(CollOp::ListGet, &[l, idx]);
    f.print(v);
    let nine = f.const_i64(9);
    let l2 = f.coll_op(CollOp::ListSet, &[l, idx, nine]);
    let v2 = f.coll_op(CollOp::ListGet, &[l2, idx]);
    f.print(v2);
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    let p = pb.build().unwrap();
    let out = check("list", &p);
    assert_eq!(out, vec!["3", "2", "9"]);
}

#[test]
fn rtlib_dict_set_get_len() {
    // d = new_dict(); d = dict_set(d, 5, 50); d = dict_set(d, 7, 70); print(dict_get(d,5)); print(dict_len(d))
    let mut f = FnBuilder::new("main", &[]);
    let d = f.coll_op(CollOp::NewDict, &[]);
    let k5 = f.const_i64(5);
    let v50 = f.const_i64(50);
    let d = f.coll_op(CollOp::DictSet, &[d, k5, v50]);
    let k7 = f.const_i64(7);
    let v70 = f.const_i64(70);
    let d = f.coll_op(CollOp::DictSet, &[d, k7, v70]);
    let g = f.coll_op(CollOp::DictGet, &[d, k5]);
    f.print(g);
    let n = f.coll_op(CollOp::Len, &[d]);
    f.print(n);
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    let p = pb.build().unwrap();
    let out = check("dict", &p);
    assert_eq!(out, vec!["50", "2"]);
}
