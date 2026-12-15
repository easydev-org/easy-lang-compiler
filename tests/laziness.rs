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

fn native_stdout(p: &easy_lang_ir::Program) -> String {
    let elf = easy_lang_frontends::ssa_native::compile_program_elf_for(p, easy_elf::Target::Linux)
        .expect("elf");
    let path = format!("/tmp/lazy_{}_{}.elf_", std::process::id(), p.funcs.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

#[test]
fn native_force_matches_interpreter() {
    // Root-cause regression: the native reachability scan did not follow `MakeThunk` targets, so the
    // thunked function was compiled as a 0-stub and `Force` yielded 0. Both no-capture and
    // capture-passing thunks must now return what the interpreter does.
    for caps in [0usize, 1usize] {
        let mut pb = ProgramBuilder::new();
        let params: &[(&str, easy_lang_ir::Ty)] = if caps == 0 { &[] } else { &[("x", easy_lang_ir::Ty::I64)] };
        let mut s = FnBuilder::new("side", params);
        let v = if caps == 0 {
            s.const_i64(7)
        } else {
            s.load("x").unwrap()
        };
        s.ret(v);
        let si = pb.add(s.finish());
        let mut m = FnBuilder::new("main", &[]);
        let cap = if caps == 0 { Vec::new() } else { vec![m.const_i64(7)] };
        let t = m.make_thunk(si, &cap);
        let f = m.force(t);
        m.print(f);
        let z = m.const_i64(0);
        m.ret(z);
        pb.add(m.finish());
        let p = pb.build().unwrap();
        let it = run(&p);
        assert_eq!(native_stdout(&p), it.join("\n"), "native Force (caps={})", caps);
    }
}
