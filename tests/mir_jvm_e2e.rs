//! End-to-end proof MIR drives a JVM target: HIR -> MIR -> verify -> opt -> mir_jvm -> Jasmin ->
//! java. Uses int32 locals (no conv churn) for the integer/loop subset.
use easy_lang_ir::*;

fn run(p: &Program, tag: &str) -> String {
    let m = easy_lang_mir::lower_program(p).expect("lower");
    easy_lang_mir::verify_program(&m).expect("verify");
    let m = easy_lang_mir::optimize(m);
    let j = easy_backend_jvm::mir_jvm::compile_jvm(&m).expect("mir->jvm");
    let d = format!("/tmp/mir_jvm_{}", tag);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(format!("{d}/EasyProgram.j"), &j).unwrap();
    let o = std::process::Command::new("jasmin").arg("EasyProgram.j").current_dir(&d).output().expect("jasmin");
    if !o.status.success() {
        panic!("jasmin failed: {}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    }
    let o = std::process::Command::new("java").args(["-cp", &d, "EasyProgram"]).output().expect("java");
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

fn sum_loop(n0: i64) -> Program {
    let mut f = FnBuilder::new("main", &[]);
    let zero = f.const_i64(0);
    f.define("s", zero);
    f.define("i", zero);
    f.while_loop(
        |b| { let i = b.load("i")?; let n = b.const_i64(n0); Ok(b.bin(BinOp::Lt, i, n)) },
        |b| {
            let s = b.load("s")?; let i = b.load("i")?;
            let ns = b.bin(BinOp::Add, s, i);
            b.define("s", ns);
            let i = b.load("i")?; let one = b.const_i64(1);
            let ni = b.bin(BinOp::Add, i, one);
            b.define("i", ni);
            Ok(())
        },
    ).unwrap();
    let s = f.load("s").unwrap();
    f.print(s);
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    pb.build().unwrap()
}

#[test]
fn mir_jvm_arith() {
    let mut f = FnBuilder::new("main", &[]);
    let a = f.const_i64(2); let b = f.const_i64(3);
    let s = f.bin(BinOp::Add, a, b);
    let c = f.const_i64(4);
    let m = f.bin(BinOp::Mul, s, c);
    let ten = f.const_i64(10); let two = f.const_i64(2);
    let d = f.bin(BinOp::Div, ten, two);
    let r = f.bin(BinOp::Sub, m, d);
    f.print(r);
    let z = f.const_i64(0); f.ret(z);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let out = run(&pb.build().unwrap(), "arith");
    assert_eq!(out.trim(), "15", "mir->jvm arith: {out}");
}

#[test]
fn mir_jvm_sum_loop() {
    let out = run(&sum_loop(10), "loop10");
    assert_eq!(out.trim(), "45", "mir->jvm sum 0..10: {out}");
    let out = run(&sum_loop(1000), "loop1000");
    assert_eq!(out.trim(), "499500", "mir->jvm sum 0..1000: {out}");
}
