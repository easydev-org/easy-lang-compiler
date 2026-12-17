//! MIR->native on an array loop: verify correctness and rough performance of the MIR path.
use easy_lang_ir::*;

fn build(p: &Program) -> Vec<u8> {
    let m = easy_lang_mir::lower_program(p).expect("lower");
    easy_lang_mir::verify_program(&m).expect("verify");
    let m = easy_lang_mir::optimize(m);
    easy_lang_backends::mir_native::compile_program_elf(&m).expect("mir->native")
}

fn run(elf: &[u8], tag: &str) -> String {
    let path = format!("/tmp/mir_arr_{}.elf", tag);
    std::fs::write(&path, elf).unwrap();
    let _ = std::process::Command::new("chmod").arg("+x").arg(&path).status();
    let o = std::process::Command::new("timeout").arg("20").arg(&path).output().expect("run");
    String::from_utf8_lossy(&o.stdout).into_owned()
}

/// sum = 0; i=0; while i<n { a[i]=i*3 % 1000; sum+=a[i]; i++ } print(sum)
fn array_loop(n0: i64) -> Program {
    let mut f = FnBuilder::new("main", &[]);
    let n = f.const_i64(n0);
    let n1 = { let one = f.const_i64(1); f.bin(BinOp::Add, n, one) };
    let a = f.zeros(&[n1]);
    f.define("a", a);
    let zero = f.const_i64(0);
    f.define("i", zero);
    f.define("sum", zero);
    f.while_loop(
        |b| { let i = b.load("i")?; let n = b.const_i64(n0); Ok(b.bin(BinOp::Lt, i, n)) },
        |b| {
            let i = b.load("i")?;
            let a = b.load("a")?;
            let three = b.const_i64(3);
            let m = b.bin(BinOp::Mul, i, three);
            let thousand = b.const_i64(1000);
            let v = b.bin(BinOp::Mod, m, thousand);
            let one = b.const_i64(1);
            let i1 = b.bin(BinOp::Add, i, one);
            let n = b.const_i64(n0);
            let l1 = b.bin(BinOp::Add, n, one);
            b.arr_set_bounded(a, i1, l1, v);
            b.define("a", a);
            // sum += a[i]
            let a2 = b.load("a")?;
            let load = b.arr_index_bounded(a2, i1, l1);
            let s = b.load("sum")?;
            let ns = b.bin(BinOp::Add, s, load);
            b.define("sum", ns);
            let i2 = b.load("i")?;
            let one2 = b.const_i64(1);
            let ni = b.bin(BinOp::Add, i2, one2);
            b.define("i", ni);
            Ok(())
        },
    ).unwrap();
    let s = f.load("sum").unwrap();
    f.print(s);
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    pb.build().unwrap()
}

#[test]
fn mir_native_array_loop_correct() {
    let p = array_loop(100000);
    let out = run(&build(&p), "100k");
    // reference via HIR interpreter
    let h = easy_lang_runtime::Interp::run_program(&p).expect("hir");
    assert_eq!(out.trim(), h[0].trim(), "mir->native array loop vs HIR");
}

#[test]
fn mir_native_array_loop_perf() {
    let p = array_loop(50_000_000);
    let elf = build(&p);
    let path = "/tmp/mir_arr_50m.elf";
    std::fs::write(path, &elf).unwrap();
    let _ = std::process::Command::new("chmod").arg("+x").arg(path).status();
    let mut best = u128::MAX;
    for _ in 0..3 {
        let t = std::time::Instant::now();
        let out = std::process::Command::new(path).output().expect("run");
        let ms = t.elapsed().as_millis();
        if ms < best { best = ms; }
        // sanity: must print a number
        assert!(!String::from_utf8_lossy(&out.stdout).trim().is_empty());
    }
    eprintln!("mir->native array loop 50M: {}ms", best);
}
