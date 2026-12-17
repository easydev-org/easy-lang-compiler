//! MIR->JVM coroutines: SpawnTask multi-arg + Await via virtual threads.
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
fn mir_jvm_spawn_await_multi_arg() {
    let p = multi_arg();
    let m = easy_lang_mir::lower_program(&p).expect("lower");
    easy_lang_mir::verify_program(&m).expect("verify");
    let m = easy_lang_mir::optimize(m);
    let j = easy_backend_jvm::mir_jvm::compile_jvm(&m).expect("mir->jvm");
    let d = "/tmp/mir_jvm_coro";
    std::fs::create_dir_all(d).unwrap();
    std::fs::write(format!("{d}/EasyProgram.j"), &j).unwrap();
    let o = std::process::Command::new("jasmin").arg("EasyProgram.j").current_dir(d).output().unwrap();
    if !o.status.success() {
        panic!("jasmin: {}\n{}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr), String::from_utf8_lossy(&j));
    }
    let o = std::process::Command::new("java").args(["-cp", d, "EasyProgram"]).output().unwrap();
    let out = String::from_utf8_lossy(&o.stdout);
    assert_eq!(out.trim(), "703", "mir->jvm spawn/await: {}{}", out, String::from_utf8_lossy(&o.stderr));
    let text = String::from_utf8_lossy(&j);
    assert!(text.contains("java/lang/Thread$Builder$OfVirtual") || text.contains("Thread/ofVirtual"));
    assert!(text.contains("Thread/join"));
}
