//! MIR->native on programs using the MIR-written list runtime (rtlib linked as direct calls).
use easy_lang_ir::*;

fn build_run(p: &Program, tag: &str) -> String {
    let m = easy_lang_mir::lower_program(p).expect("lower");
    easy_lang_mir::verify_program(&m).expect("verify");
    let m = easy_lang_mir::optimize(m);
    let elf = easy_lang_backends::mir_native::compile_program_elf(&m).expect("mir->native");
    let path = format!("/tmp/mir_native_rtlib_{tag}.elf");
    std::fs::write(&path, &elf).unwrap();
    let _ = std::process::Command::new("chmod").arg("+x").arg(&path).status();
    let o = std::process::Command::new("timeout").arg("10").arg(&path).output().expect("run");
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn mir_native_rtlib_list() {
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
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    let p = pb.build().unwrap();
    let out = build_run(&p, "list");
    assert_eq!(out.trim(), "3\n2", "mir-native rtlib list: {out:?}");
}

#[test]
fn mir_native_rtlib_dict() {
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
    let out = build_run(&p, "dict");
    assert_eq!(out.trim(), "50\n2", "mir-native rtlib dict: {out:?}");
}
