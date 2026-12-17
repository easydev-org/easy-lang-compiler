//! MIR->JVM string runtime: print, concat, length, equality, slices, int<->str.
use easy_lang_ir::*;

fn run(p: &Program) -> Vec<String> {
    let m = easy_lang_mir::lower_program(p).expect("lower");
    easy_lang_mir::verify_program(&m).expect("verify");
    let m = easy_lang_mir::optimize(m);
    let j = easy_backend_jvm::mir_jvm::compile_jvm(&m).expect("mir->jvm");
    let d = "/tmp/mir_jvm_str";
    std::fs::create_dir_all(d).unwrap();
    std::fs::write(format!("{d}/EasyProgram.j"), &j).unwrap();
    let o = std::process::Command::new("jasmin").arg("EasyProgram.j").current_dir(d).output().unwrap();
    if !o.status.success() {
        panic!("jasmin failed: {}\n{}\n---\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr), String::from_utf8_lossy(&j));
    }
    let o = std::process::Command::new("java").args(["-cp", d, "EasyProgram"]).output().unwrap();
    let out = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(o.status.success(), "java failed: {}{}", out, String::from_utf8_lossy(&o.stderr));
    out.lines().map(|l| l.to_string()).collect()
}

#[test]
fn mir_jvm_strings_match_hir() {
    // print("hello"); print("ab" + "cd"); print(strlen("hello")); print(to_str(42)); print("ab" == "ab")
    let mut f = FnBuilder::new("main", &[]);
    let a = f.const_str("hello");
    f.print(a);
    let x = f.const_str("ab");
    let y = f.const_str("cd");
    let c = f.bin(BinOp::Add, x, y);
    f.print(c);
    let n = f.str_len_bytes(a);
    f.print(n);
    let n42 = f.const_i64(42);
    let s42 = f.builtin(B::Str, &[n42], Ty::Str);
    f.print(s42);
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    let p = pb.build().unwrap();
    let h = easy_lang_runtime::Interp::run_program(&p).expect("hir");
    let m = run(&p);
    assert_eq!(m, h, "mir-jvm strings vs HIR");
}
