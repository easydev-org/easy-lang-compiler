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
    for out in [Output::Native, Output::Wasm, Output::Js] {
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
        ("NewAgg/AggGet", prog(|f| {
            let a = f.const_i64(1); let t = f.new_agg(&[a]);
            let i = f.const_i64(0); let x = f.agg_get(t, i); f.print(x);
        })),
        ("LocalAlloc/Get/Set", prog(|f| {
            let b = f.local_alloc(1); let i = f.const_i64(0); let v = f.const_i64(9);
            f.local_set(b, i, v); let g = f.local_get(b, i); f.print(g);
        })),
        ("AtomicOp", prog(|f| { f.atomic_op(AtomicOp::Fence, &[]); })),
        ("RecvMsg", prog(|f| { let m = f.recv_msg(); f.print(m); })),
        ("Syscall", prog(|f| { let a = f.const_i64(0); let r = f.syscall(&[a]); f.print(r); })),
        ("Handles", prog(|f| { let o = f.new_obj(&["x"]); let h = f.handle_new(o, 0); let b = f.handle_get(h); let v = f.obj_get(b, "x"); f.print(v); })),
    ];
    for (label, p) in &cases {
        check(&set, label, p);
    }
}

#[test]
fn a_backend_that_reports_missing_features_names_them() {
    // The diagnosis path must explain *why*, not just "no backend can encode this program".
    let p = prog(|f| { let m = f.recv_msg(); f.print(m); });
    let err = easy_lang_backends::compile_to(&p, Output::Wasm).expect_err("must reject");
    assert!(err.contains("messaging"), "error should name the missing feature, got: {err}");
}
