//! The feature gate must never disagree with actual codegen. Twice it did:
//!
//!   * `TyOf` was bucketed under `Feature::Strings`, so every backend claimed it could compile a
//!     tagging program — and then the JS backend failed at codegen while wasm silently emitted 0.
//!   * `StrLenBytes`/`StrCharCount` were also under `Strings`, so wasm's gate said yes while
//!     `ssa_wasm_supported` said no.
//!
//! `select()` (which drives `compile_to`) and `compile()` must agree, one way or the other, for
//! every instruction family on every backend. This test is the guard against that class of bug.
use easy_lang_backends::{default_set, Backends};
use easy_lang_backend_core::Output;
use easy_lang_ir::*;

const ALL_OUTPUTS: [Output; 6] =
    [Output::Native, Output::Wasm, Output::Js, Output::Jvm, Output::Clr, Output::Beam];

fn prog(build: impl Fn(&mut FnBuilder)) -> Program {
    let mut f = FnBuilder::new("main", &[]);
    build(&mut f);
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    pb.build().unwrap()
}

fn check(set: &Backends, label: &str, p: &Program) {
    // `compile_to` optimizes the program first (constant folding/DCE), which can remove the very
    // instructions that made a target infeasible — but cannot add features. So selection must be
    // evaluated on the SAME optimized program for a fair, exact comparison.
    let p = &easy_lang_ir::optimize::optimize(p.clone());
    for out in ALL_OUTPUTS {
        let selected = set.select(out, p).is_some();
        let compiled = easy_lang_backends::compile_to(p, out).is_ok();
        assert_eq!(
            selected, compiled,
            "gate mismatch for `{}` on {:?}: select()={} but compile()={}",
            label, out, selected, compiled
        );
    }
}

#[test]
fn gate_and_codegen_agree_on_every_feature_family() {
    let set = default_set();
    let cases: Vec<(&str, Program)> = vec![
        ("TyOf", prog(|f| { let b = f.const_bool(true); let t = f.ty_tag(b); f.print(t); })),
        ("StrLenBytes", prog(|f| { let s = f.const_str("hello"); let n = f.str_len_bytes(s); f.print(n); })),
        ("StrCharCount", prog(|f| { let s = f.const_str("x"); let n = f.str_char_count(s); f.print(n); })),
        ("VecOp", prog(|f| { let v = f.vec_op(VecOp::New, &[]); let n = f.vec_op(VecOp::Len, &[v]); f.print(n); })),
        ("MapOp", prog(|f| {
            let k = f.const_i64(1); let v = f.const_i64(2);
            let m = f.map_op(MapKind::New, &[k, v]);
            let c = f.map_op(MapKind::Count, &[m]); f.print(c);
        })),
        ("LocalAlloc/Get/Set", prog(|f| {
            let b = f.local_alloc(1); let i = f.const_i64(0); let v = f.const_i64(9);
            f.local_set(b, i, v); let g = f.local_get(b, i); f.print(g);
        })),
        ("AtomicOp", prog(|f| { f.atomic_op(AtomicOp::Fence, &[]); })),
        ("RecvMsg", prog(|f| { let _m = f.recv_msg(); })),
        ("Syscall", prog(|f| { let a = f.const_i64(0); let r = f.syscall(&[a]); f.print(r); })),
        ("Handles", prog(|f| { let o = f.new_obj(&["x"]); let h = f.handle_new(o, 0); let b = f.handle_get(h); let v = f.obj_get(b, "x"); f.print(v); })),
        ("CtxSwitch (stackful fiber)", prog(|f| { let s = f.const_i64(0); let n = f.const_i64(0); f.ctx_switch(s, n); })),
        ("SpawnTask/Await (coroutine)", prog(|f| { let h = f.spawn_task(0, &[]); let r = f.await_task(h); f.print(r); })),
        ("NewRec/FieldGet", prog(|f| { let a = f.const_i64(1); let r = f.new_rec(&[("x", a)]); let _v = f.field_get(r, "x"); })),
        ("NewAgg/AggGet (types)", prog(|f| { let a = f.const_i64(1); let t = f.new_agg(&[a]); let i = f.const_i64(0); let _x = f.agg_get(t, i); })),
        ("F64 (float)", prog(|f| { let a = f.const_f64(1.5); f.print(a); })),
    ];
    for (label, p) in &cases {
        check(&set, label, p);
    }
}

/// The comprehensive declared-vs-codegen matrix: for every instruction family, selection and
/// compilation must agree on all six targets. This is the audit that found the `NewAgg`/`NewRec`/
/// `RecvMsg`/`StrLenBytes` drift where a backend declared a feature but lacked the codegen.
#[test]
fn every_family_agrees_on_all_six_targets() {
    let set = default_set();
    let cases: Vec<(&str, Program)> = vec![
        ("F64", prog(|f| { let a = f.const_f64(1.5); f.print(a); })),
        ("StrLenBytes", prog(|f| { let s = f.const_str("hi"); let n = f.str_len_bytes(s); f.print(n); })),
        ("StrCharCount", prog(|f| { let s = f.const_str("hi"); let n = f.str_char_count(s); f.print(n); })),
        ("NewAgg", prog(|f| { let a = f.const_i64(1); let t = f.new_agg(&[a]); let i = f.const_i64(0); let _x = f.agg_get(t, i); })),
        ("NewRec", prog(|f| { let a = f.const_i64(1); let r = f.new_rec(&[("x", a)]); let _v = f.field_get(r, "x"); })),
        ("NewObj", prog(|f| { let o = f.new_obj(&["x"]); let i = f.const_i64(9); f.obj_set(o, "x", i); let _v = f.obj_get(o, "x"); })),
        ("ArrOp", prog(|f| { let l = f.const_i64(4); let a = f.const_i64(0); let v = f.const_i64(1); f.arr_set_bounded(a, a, l, v); let _x = f.arr_index_bounded(a, a, l); })),
        ("VecOp", prog(|f| { let v = f.vec_op(VecOp::New, &[]); let _n = f.vec_op(VecOp::Len, &[v]); })),
        ("MapOp", prog(|f| { let k = f.const_i64(1); let v = f.const_i64(2); let m = f.map_op(MapKind::New, &[k, v]); let _c = f.map_op(MapKind::Count, &[m]); })),
        ("LocalAlloc", prog(|f| { let b = f.local_alloc(1); let i = f.const_i64(0); let v = f.const_i64(9); f.local_set(b, i, v); let _g = f.local_get(b, i); })),
        ("HandleNew", prog(|f| { let o = f.new_obj(&["x"]); let h = f.handle_new(o, 0); let _b = f.handle_get(h); })),
        ("GcCompact", prog(|f| { let roots = f.const_i64(0); f.gc_compact(roots); })),
        ("SendMsg/RecvMsg", prog(|f| { let t = f.const_str("k"); let v = f.const_i64(1); f.send_msg(t, v); let _m = f.recv_msg(); })),
        ("Syscall", prog(|f| { let a = f.const_i64(0); let _r = f.syscall(&[a]); })),
        ("MemAlloc", prog(|f| { let p = f.mem_alloc(4); let v = f.const_i64(3); f.mem_store(p, v); let _x = f.mem_load(p); })),
        ("AtomicOp", prog(|f| { f.atomic_op(AtomicOp::Fence, &[]); })),
        ("Raise", prog(|f| { let v = f.const_i64(1); let t = f.const_str("e"); f.raise_runtime(v, t); let _p = f.exc_pending(); })),
        ("SpawnTask", prog(|f| { let h = f.spawn_task(0, &[]); let _r = f.await_task(h); })),
        ("CtxSwitch", prog(|f| { let s = f.const_i64(0); let n = f.const_i64(0); f.ctx_switch(s, n); })),
    ];
    for (label, p) in &cases {
        check(&set, label, p);
    }
}

#[test]
fn a_backend_that_reports_missing_features_names_them() {
    // The diagnosis path must explain *why*, not just "no backend can encode this program".
    let p = prog(|f| { let _m = f.recv_msg(); });
    let err = easy_lang_backends::compile_to(&p, Output::Wasm).expect_err("must reject");
    assert!(err.contains("messaging"), "error should name the missing feature, got: {err}");
}
