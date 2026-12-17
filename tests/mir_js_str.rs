//! MIR->JS string printing / concatenation equality against the HIR interpreter.
use easy_lang_ir::*;

fn run(p: &Program) -> Vec<String> {
    let m = easy_lang_mir::lower_program(p).expect("lower");
    easy_lang_mir::verify_program(&m).expect("verify");
    let m = easy_lang_mir::optimize(m);
    let js = easy_backend_js::mir_js::compile_js(&m).expect("mir->js");
    let path = "/tmp/mir_js_str.js";
    std::fs::write(path, &js).unwrap();
    let o = std::process::Command::new("node").arg(path).output().expect("node");
    let out = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(o.status.success(), "node failed: {}{}", out, String::from_utf8_lossy(&o.stderr));
    out.lines().map(|l| l.to_string()).collect()
}

#[test]
fn mir_js_strings_match_hir() {
    // print("hello"); print("ab" + "cd"); print(str_len("hello"))
    let mut f = FnBuilder::new("main", &[]);
    let a = f.const_str("hello");
    f.print(a);
    let x = f.const_str("ab");
    let y = f.const_str("cd");
    let c = f.bin(BinOp::Add, x, y);
    f.print(c);
    let n = f.str_len_bytes(a);
    f.print(n);
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    let p = pb.build().unwrap();
    let h = easy_lang_runtime::Interp::run_program(&p).expect("hir");
    let m = run(&p);
    assert_eq!(m, h, "mir-js strings vs HIR");
}
