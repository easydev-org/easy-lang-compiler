// Native lowering for the dict/list mutating builtins: Pop, DictPop, SetDefault, DictUpdate,
// Replace3 — previously these fell to the native catch-all and (before the reject guard) would
// silently return 0; after the guard they were a compile error. Now they are IMPLEMENTED on native
// and verified at the SSA level (interp==native), so no Opal/probe program that uses them needs to
// be rejected. (Note: Opal's own native code path is independently incomplete/unexercised — no Opal
// test targets AOT — so these are validated by building the IR directly, the way the backend sees it.)
use easy_lang_frontends::{ir::B, ssa, ssa_native};
use ssa::{CollOp, FnBuilder, ProgramBuilder, Ty};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(prog: &ssa::Program, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let elf = ssa_native::compile_program_elf_for(prog, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/native_builtin_mut_{}_{}_{}.elf_", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(out.status.code(), Some(0), "native must exit cleanly");
    String::from_utf8_lossy(&out.stdout).lines().collect::<Vec<_>>().join(",")
}

fn interp(prog: &ssa::Program) -> String {
    ssa::Interp::run_program(prog).expect("interp").join(",")
}

#[test]
fn list_pop_returns_last_and_shrinks() {
    let mut f = FnBuilder::new("main", &[]);
    let a = f.const_i64(10); let b = f.const_i64(20); let c = f.const_i64(30);
    let lst = f.coll_op(CollOp::NewList, &[a, b, c]);
    let popped = f.builtin(B::Pop, &[lst], Ty::I64); f.print(popped);
    let len = f.coll_op(CollOp::Len, &[lst]); f.print(len);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let prog = pb.build().unwrap();
    assert_eq!(interp(&prog), "30,2");
    assert_eq!(native(&prog, "pop"), "30,2");
}

#[test]
fn dict_pop_removes_and_returns() {
    let mut f = FnBuilder::new("main", &[]);
    let k1 = f.const_i64(1); let v1 = f.const_i64(10); let k2 = f.const_i64(2); let v2 = f.const_i64(20);
    let d = f.coll_op(CollOp::NewDict, &[k1, v1, k2, v2]);
    let popped = f.builtin(B::DictPop, &[d, k1], Ty::I64); f.print(popped);
    let len = f.coll_op(CollOp::Len, &[d]); f.print(len);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let prog = pb.build().unwrap();
    assert_eq!(interp(&prog), "10,1");
    assert_eq!(native(&prog, "dpop"), "10,1");
}

#[test]
fn set_default_existing_or_default() {
    let mut f = FnBuilder::new("main", &[]);
    let k1 = f.const_i64(1); let v1 = f.const_i64(10);
    let d = f.coll_op(CollOp::NewDict, &[k1, v1]);
    let m9 = f.const_i64(-9);
    let a = f.builtin(B::SetDefault, &[d, k1, m9], Ty::I64); f.print(a); // present -> 10
    let k9 = f.const_i64(9); let m8 = f.const_i64(-8);
    let b = f.builtin(B::SetDefault, &[d, k9, m8], Ty::I64); f.print(b); // absent -> -8
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let prog = pb.build().unwrap();
    assert_eq!(interp(&prog), "10,-8");
    assert_eq!(native(&prog, "sd"), "10,-8");
}

#[test]
fn dict_update_merges_and_overwrites() {
    let mut f = FnBuilder::new("main", &[]);
    let k1 = f.const_i64(1); let v1 = f.const_i64(10);
    let d = f.coll_op(CollOp::NewDict, &[k1, v1]);
    let k1b = f.const_i64(1); let v2 = f.const_i64(99); let k3 = f.const_i64(3); let v3 = f.const_i64(30);
    let d2 = f.coll_op(CollOp::NewDict, &[k1b, v2, k3, v3]);
    let merged = f.builtin(B::DictUpdate, &[d, d2], Ty::Unit);
    let len = f.coll_op(CollOp::Len, &[merged]); f.print(len);           // 2 keys
    let one = f.const_i64(1);
    let got = f.coll_op(CollOp::DictGet, &[merged, one]); f.print(got);  // overwritten -> 99
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let prog = pb.build().unwrap();
    assert_eq!(interp(&prog), "2,99");
    assert_eq!(native(&prog, "du"), "2,99");
}

#[test]
fn replace3_same_as_replace() {
    // Replace3 (3-arg) lowers to the same string replace as 2-arg on native.
    let mut f = FnBuilder::new("main", &[]);
    let s = f.const_str("aXbXc"); let from = f.const_str("X"); let to = f.const_str("-");
    let r = f.builtin(B::Replace3, &[s, from, to], Ty::Str); f.print(r);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let prog = pb.build().unwrap();
    assert_eq!(interp(&prog), "a-b-c");
    assert_eq!(native(&prog, "rep3"), "a-b-c");
}
