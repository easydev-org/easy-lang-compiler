//! MIR->native coroutines: SpawnTask multi-arg + Await via clone() goroutine + futex.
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
fn mir_native_spawn_await_multi_arg() {
    let p = multi_arg();
    let m = easy_lang_mir::lower_program(&p).expect("lower");
    easy_lang_mir::verify_program(&m).expect("verify");
    let m = easy_lang_mir::optimize(m);
    let elf = easy_lang_backends::mir_native::compile_program_elf(&m).expect("mir->native");
    let path = "/tmp/mir_native_coro.elf";
    std::fs::write(path, &elf).unwrap();
    let _ = std::process::Command::new("chmod").arg("+x").arg(path).status();
    let o = std::process::Command::new("timeout").arg("10").arg(path).output().expect("run");
    assert_eq!(
        String::from_utf8_lossy(&o.stdout).trim(), "703",
        "mir->native spawn/await: stdout={} stderr={}",
        String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)
    );
}
