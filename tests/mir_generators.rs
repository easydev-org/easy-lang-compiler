//! Generators through MIR: GenNew/GenStep/Yield lowered as eager collection + cursor block.
use easy_lang_ir::*;

fn prog() -> Program {
    // gen f(n): for i in 0..n { yield i*10 } ; main: g = gen_new(f,[3]); loop over gen_step
    let mut pb = ProgramBuilder::new();
    {
        let mut b = FnBuilder::new("f", &[("n", Ty::I64)]);
        let zero = b.const_i64(0);
        b.define("i", zero);
        b.while_loop(
            |b| { let i = b.load("i")?; let n = b.load("n")?; Ok(b.bin(BinOp::Lt, i, n)) },
            |b| {
                let i = b.load("i")?;
                let ten = b.const_i64(10);
                let v = b.bin(BinOp::Mul, i, ten);
                b.yield_val(v);
                let i = b.load("i")?; let one = b.const_i64(1);
                let ni = b.bin(BinOp::Add, i, one);
                b.define("i", ni);
                Ok(())
            },
        ).unwrap();
        let z = b.const_i64(0);
        b.ret(z);
        pb.add(b.finish());
    }
    {
        let mut b = FnBuilder::new("main", &[]);
        let n = b.const_i64(3);
        let g = b.gen_new(0, &[n]);
        let (v, found) = b.gen_step(g);
        // print up to 5 steps: print v and found
        b.print(v);
        b.print(found);
        for _ in 0..4 {
            let (v, found) = b.gen_step(g);
            b.print(v);
            b.print(found);
        }
        let z = b.const_i64(0);
        b.ret(z);
        pb.add(b.finish());
    }
    pb.build().unwrap()
}

#[test]
fn mir_generators_eager_collection() {
    let p = prog();
    let m = easy_lang_mir::lower_program(&p).expect("lower");
    easy_lang_mir::verify_program(&m).expect("verify");
    let m = easy_lang_mir::optimize(m);
    // reference via the HIR interpreter
    let h = easy_lang_runtime::Interp::run_program(&p).expect("hir");
    // MIR interpreter (no Gen lowering in the interp; check the MIR carries the right results via
    // the native ELF run)
    let elf = easy_lang_backends::mir_native::compile_program_elf(&m).expect("mir->native");
    let path = "/tmp/mir_gen.elf";
    std::fs::write(path, &elf).unwrap();
    let _ = std::process::Command::new("chmod").arg("+x").arg(path).status();
    let o = std::process::Command::new("timeout").arg("10").arg(path).output().unwrap();
    let got: Vec<String> = String::from_utf8_lossy(&o.stdout).lines().map(|s| s.to_string()).collect();
    assert_eq!(got, h, "generator values match HIR interpreter");
}
