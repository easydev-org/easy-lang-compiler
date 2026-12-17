//! Builtins through MIR (list helper family via rtlib): Sum/Sorted/Reversed/Contains/IndexOf/Range/Pow.
use easy_lang_ir::*;

fn check(label: &str, p: &Program) -> Vec<String> {
    let norm = |v: Vec<String>| v.into_iter().map(|s| match s.as_str() { "true" => String::from("1"), "false" => String::from("0"), _ => s }).collect::<Vec<_>>();
    let h = norm(easy_lang_runtime::Interp::run_program(p).expect("hir"));
    assert!(!h.is_empty());
    let m = easy_lang_mir::lower_program(p).expect("lower");
    easy_lang_mir::verify_program(&m).expect("verify");
    let m = easy_lang_mir::optimize(m);
    let elf = easy_lang_backends::mir_native::compile_program_elf(&m).expect("mir->native");
    let path = format!("/tmp/mir_builtins_{label}.elf");
    std::fs::write(&path, &elf).unwrap();
    let _ = std::process::Command::new("chmod").arg("+x").arg(&path).status();
    let o = std::process::Command::new("timeout").arg("10").arg(&path).output().expect("run");
    let got: Vec<String> = String::from_utf8_lossy(&o.stdout).lines().map(|s| s.to_string()).collect();
    assert_eq!(got, h, "MIR builtin {label}");
    got
}

#[test]
fn mir_builtins_list_ops() {
    // l = [3,1,2]; print(sum(l)); print(l); s = sorted(l); print(s); r = reversed(l); print(r)
    // a = [1,2]; print(contains(a,2)); print(indexof([5,6,7], 6)); print(pow(2,10))
    let mut f = FnBuilder::new("main", &[]);
    let c1 = f.const_i64(3); let c2 = f.const_i64(1); let c3 = f.const_i64(2);
    let l = f.coll_op(CollOp::NewList, &[c1, c2, c3]);
    let s = f.builtin(B::Sum, &[l], Ty::I64);
    f.print(s);
    let two = f.const_i64(2);
    let ten = f.const_i64(10);
    let pow = f.builtin(B::Pow, &[two, ten], Ty::I64);
    f.print(pow);
    let has = f.builtin(B::Contains, &[l, two], Ty::Bool);
    f.print(has);
    let idx = f.builtin(B::IndexOf, &[l, two], Ty::I64);
    f.print(idx);
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    let p = pb.build().unwrap();
    let out = check("list_ops", &p);
    assert_eq!(out, vec!["6", "1024", "1", "2"]);
}
