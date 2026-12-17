use easy_lang_frontends::ssa::*;

fn sum_loop() -> Program {
    let mut f = FnBuilder::new("main", &[]);
    let z = f.const_i64(0); f.define("s", z);
    let one = f.const_i64(1); f.define("i", one);
    f.while_loop(
        |b| { let i = b.load("i")?; let ten = b.const_i64(10); Ok(b.bin(BinOp::Le, i, ten)) },
        |b| {
            let s = b.load("s")?; let i = b.load("i")?; let ns = b.bin(BinOp::Add, s, i); b.define("s", ns);
            let i2 = b.load("i")?; let one = b.const_i64(1); let ni = b.bin(BinOp::Add, i2, one); b.define("i", ni);
            Ok(())
        },
    ).unwrap();
    let s = f.load("s").unwrap(); f.print(s);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish()); pb.build().unwrap()
}

#[test]
fn native_ssa_runs_loop_and_returns_55() {
    // Print 55 (the classic interpreter/HIR-native cross-check). Run the ELF executable.
    let p = sum_loop();
    let elf = easy_lang_frontends::ssa_native::compile_program(&p).expect("native");
    let dir = format!("/tmp/ssa_native_run_{}", std::process::id());
    let _ = std::fs::create_dir_all(&dir);
    let path = format!("{dir}/sum.elf");
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    let out = String::from_utf8_lossy(&o.stdout);
    assert_eq!(out.trim(), "55", "native SSA loop must compute 1+..+10 = 55");
    assert_eq!(o.status.code(), Some(0));
}
