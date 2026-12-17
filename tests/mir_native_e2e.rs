//! End-to-end proof that the MIR layer drives a real target: lower HIR -> MIR -> optimize ->
//! native code (cranelift) -> ELF, execute it, and check the output.
use easy_lang_ir::*;

fn build(p: &Program) -> Vec<u8> {
    let m = easy_lang_mir::lower_program(p).expect("lower to mir");
    easy_lang_mir::verify_program(&m).expect("verify mir");
    let m = easy_lang_mir::optimize(m);
    easy_lang_backends::mir_native::compile_program_elf(&m).expect("mir->native")
}

fn run_elf(elf: &[u8], tag: &str) -> String {
    let path = format!("/tmp/mir_native_{}.elf", tag);
    std::fs::write(&path, elf).unwrap();
    let _ = std::process::Command::new("chmod").arg("+x").arg(&path).status();
    let o = std::process::Command::new("timeout").arg("10").arg(&path).output().expect("run elf");
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn mir_native_arith_loop() {
    // print((2+3)*4 - 10/2) -> 15
    let mut f = FnBuilder::new("main", &[]);
    let a = f.const_i64(2);
    let b = f.const_i64(3);
    let s = f.bin(BinOp::Add, a, b);
    let c = f.const_i64(4);
    let m = f.bin(BinOp::Mul, s, c);
    let ten = f.const_i64(10);
    let two = f.const_i64(2);
    let d = f.bin(BinOp::Div, ten, two);
    let r = f.bin(BinOp::Sub, m, d);
    f.print(r);
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    let p = pb.build().unwrap();
    let out = run_elf(&build(&p), "arith");
    assert_eq!(out.trim(), "15", "mir->native arithmetic");
}

#[test]
fn mir_native_sum_loop() {
    // sum 0..10 -> 45 (loop with block params, optimized by MIR opt)
    let mut f = FnBuilder::new("main", &[]);
    let zero = f.const_i64(0);
    f.define("s", zero);
    f.define("i", zero);
    f.while_loop(
        |b| { let i = b.load("i")?; let ten = b.const_i64(10); Ok(b.bin(BinOp::Lt, i, ten)) },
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
    let p = pb.build().unwrap();
    let out = run_elf(&build(&p), "loop");
    assert_eq!(out.trim(), "45", "mir->native loop");
}
