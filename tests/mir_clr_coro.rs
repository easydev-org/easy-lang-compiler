//! MIR->CLR coroutines: SpawnTask multi-arg + Await via System.Threading.Thread.
use easy_lang_ir::*;

fn multi_arg() -> Program {
    let mut pb = ProgramBuilder::new();
    {
        let mut b = FnBuilder::new("f1", &[("x", Ty::I64), ("y", Ty::I64)]);
        let x = b.load("x").unwrap();
        let y = b.load("y").unwrap();
        let c = b.const_i64(100);
        let xa = b.bin(BinOp::Mul, x, c);
        let s = b.bin(BinOp::Add, xa, y);
        b.ret(s);
        pb.add(b.finish());
    }
    {
        let mut b = FnBuilder::new("main", &[]);
        let a0 = b.const_i64(7);
        let a1 = b.const_i64(3);
        let h = b.spawn_task(0, &[a0, a1]);
        let r = b.await_task(h);
        b.print(r);
        let z = b.const_i64(0);
        b.ret(z);
        pb.add(b.finish());
    }
    pb.build().unwrap()
}

#[test]
fn mir_clr_spawn_await_multi_arg() {
    let p = multi_arg();
    let m = easy_lang_mir::lower_program(&p).expect("lower");
    easy_lang_mir::verify_program(&m).expect("verify");
    let m = easy_lang_mir::optimize(m);
    let il = easy_backend_clr::mir_clr::compile_clr(&m).expect("mir->clr");
    let d = "/tmp/mir_clr_coro";
    std::fs::create_dir_all(d).unwrap();
    std::fs::write(format!("{d}/EasyProgram.il"), &il).unwrap();
    let o = std::process::Command::new("ilasm")
        .arg(format!("/output={d}/EasyProgram.exe"))
        .arg(format!("{d}/EasyProgram.il"))
        .output().unwrap();
    if !o.status.success() {
        panic!("ilasm: {}\n{}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr), String::from_utf8_lossy(&il));
    }
    let o = std::process::Command::new("mono").arg(format!("{d}/EasyProgram.exe")).output().unwrap();
    let out = String::from_utf8_lossy(&o.stdout);
    assert_eq!(out.trim(), "703", "mir->clr spawn/await: {}{}", out, String::from_utf8_lossy(&o.stderr));
    let text = String::from_utf8_lossy(&il);
    assert!(text.contains("System.Threading.Thread::Start"));
    assert!(text.contains("System.Threading.Thread::Join"));
}
