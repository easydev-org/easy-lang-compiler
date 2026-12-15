//! Lazy evaluation: `MakeThunk` builds a *suspended* call; `Force` evaluates it. A thunk that is
//! never forced does not run its body (real laziness) — matching Haskell's call-by-need intent
//! (here call-by-name: each Force re-evaluates).
use easy_lang_ir::{FnBuilder, ProgramBuilder};

fn run(p: &easy_lang_ir::Program) -> Vec<String> {
    easy_lang_frontends::ssa::Interp::run_program(p).expect("run")
}

#[test]
fn unforced_thunk_does_not_run() {
    // side() prints 999 if ever called; main makes a thunk but never forces it.
    let mut pb = ProgramBuilder::new();
    let mut s = FnBuilder::new("side", &[]);
    let n = s.const_i64(999); s.print(n);
    let v = s.const_i64(7); s.ret(v);
    let si = pb.add(s.finish());
    let mut m = FnBuilder::new("main", &[]);
    let _t = m.make_thunk(si, &[]);       // not forced
    let one = m.const_i64(1); m.print(one);
    let z = m.const_i64(0); m.ret(z);
    pb.add(m.finish());
    let p = pb.build().unwrap();
    assert_eq!(run(&p), vec!["1".to_string()], "an unforced thunk must not run its body");
}

#[test]
fn force_evaluates_the_thunk() {
    let mut pb = ProgramBuilder::new();
    let mut s = FnBuilder::new("side", &[]);
    let v = s.const_i64(7); s.ret(v);
    let si = pb.add(s.finish());
    let mut m = FnBuilder::new("main", &[]);
    let t = m.make_thunk(si, &[]);
    let a = m.force(t); m.print(a);
    let z = m.const_i64(0); m.ret(z);
    pb.add(m.finish());
    let p = pb.build().unwrap();
    assert_eq!(run(&p), vec!["7".to_string()], "forcing a thunk evaluates its body");
}
