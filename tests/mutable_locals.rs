//! Mutable local cells (`LocalAlloc`/`LocalGet`/`LocalSet`) — the primitive a frontend uses to
//! model captured mutable variables. Interpreter and native must agree, including mutation
//! visibility after a write.
use easy_lang_ir::{BinOp, FnBuilder, ProgramBuilder};

fn build() -> easy_lang_ir::Program {
    let mut f = FnBuilder::new("main", &[]);
    let base = f.local_alloc(2);
    let i0 = f.const_i64(0);
    let i1 = f.const_i64(1);
    let v10 = f.const_i64(10);
    f.local_set(base, i0, v10);
    let v32 = f.const_i64(32);
    f.local_set(base, i1, v32);
    let a = f.local_get(base, i0);
    let b = f.local_get(base, i1);
    let sum = f.bin(BinOp::Add, a, b);
    f.print(sum); // 42
    let v7 = f.const_i64(7);
    f.local_set(base, i0, v7);
    let c = f.local_get(base, i0);
    f.print(c); // 7 — the write is visible
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    pb.build().unwrap()
}

#[test]
fn interpreter_reads_and_writes_locals() {
    let p = build();
    let out = easy_lang_frontends::ssa::Interp::run_program(&p).expect("run");
    assert_eq!(out, vec!["42".to_string(), "7".to_string()]);
}

#[test]
fn native_matches_interpreter_for_locals() {
    let p = build();
    let it = easy_lang_frontends::ssa::Interp::run_program(&p).expect("run");
    let elf = easy_lang_frontends::ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux)
        .expect("elf");
    let path = format!("/tmp/locals_{}.elf_", std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    let nat = String::from_utf8_lossy(&o.stdout).trim().to_string();
    assert_eq!(nat, it.join("\n"), "native local cells must match the interpreter");
}
