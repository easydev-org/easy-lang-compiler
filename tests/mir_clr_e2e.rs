//! End-to-end proof MIR drives a CLR target: HIR -> MIR -> verify -> optimize -> mir_clr -> ilasm
//! -> mono. Uses int32 locals for the integer/loop subset.
use easy_lang_ir::*;

fn run(p: &Program, tag: &str) -> String {
    let m = easy_lang_mir::lower_program(p).expect("lower");
    easy_lang_mir::verify_program(&m).expect("verify");
    let m = easy_lang_mir::optimize(m);
    let il = easy_backend_clr::mir_clr::compile_clr(&m).expect("mir->clr");
    let d = format!("/tmp/mir_clr_{}", tag);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(format!("{d}/EasyProgram.il"), &il).unwrap();
    let o = std::process::Command::new("ilasm")
        .arg(format!("/output={d}/EasyProgram.exe"))
        .arg(format!("{d}/EasyProgram.il"))
        .output().expect("ilasm");
    if !o.status.success() {
        panic!("ilasm failed: {}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    }
    let o = std::process::Command::new("mono").arg(format!("{d}/EasyProgram.exe")).output().expect("mono");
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
fn mir_clr_arith() {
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
    assert_eq!(out.trim(), "15", "mir->clr arith: {out}");
}

#[test]
fn mir_clr_sum_loop() {
    let out = run(&sum_loop(10), "loop10");
    assert_eq!(out.trim(), "45", "mir->clr sum 0..10: {out}");
    let out = run(&sum_loop(1000), "loop1000");
    assert_eq!(out.trim(), "499500", "mir->clr sum 0..1000: {out}");
}
