//! MIR->native string runtime: StrConcat / StrEq / StrSlice / IntToStr / StrToInt.
use easy_lang_ir::*;

fn run(p: &Program, tag: &str) -> Vec<String> {
    let m = easy_lang_mir::lower_program(p).expect("lower");
    easy_lang_mir::verify_program(&m).expect("verify");
    let m = easy_lang_mir::optimize(m);
    let elf = easy_lang_backends::mir_native::compile_program_elf(&m).expect("mir->native");
    let path = format!("/tmp/mir_nstr_{tag}.elf");
    std::fs::write(&path, &elf).unwrap();
    let _ = std::process::Command::new("chmod").arg("+x").arg(&path).status();
    let o = std::process::Command::new("timeout").arg("10").arg(&path).output().expect("run");
    String::from_utf8_lossy(&o.stdout).lines().map(|s| s.to_string()).collect()
}

#[test]
fn mir_native_string_runtime() {
    // print("ab" + "cd") => abcd ; print("x" == "x") ; print(str(42)) ; print(to_str(slice("hello",1,4)))
    let mut f = FnBuilder::new("main", &[]);
    let ab = f.const_str("ab");
    let cd = f.const_str("cd");
    let cat = f.bin(BinOp::Add, ab, cd);
    f.print(cat);
    let x = f.const_str("x");
    let eq = f.bin(BinOp::Eq, x, x);
    f.print(eq);
    let n42 = f.const_i64(42);
    let s42 = f.builtin(B::Str, &[n42], Ty::Str);
    f.print(s42);
    let hello = f.const_str("hello");
    let one = f.const_i64(1);
    let four = f.const_i64(4);
    let sl = f.coll_op_ty(CollOp::Slice, &[hello, one, four], Ty::Str);
    f.print(sl);
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    let p = pb.build().unwrap();
    let h = easy_lang_runtime::Interp::run_program(&p).expect("hir");
    let out = run(&p, "rt");
    assert_eq!(out, h, "native string runtime vs HIR");
    assert_eq!(out, vec!["abcd", "true", "42", "ell"]);
}
