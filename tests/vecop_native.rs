//! Growable i64 vectors (`VecOp`) — `New`/`Push`/`Len`/`Get`/`Set`. These were a 0-stub on the
//! native backend while the interpreter implemented them, so a frontend using a mutable vec
//! (e.g. Gorn) worked interpreted and produced garbage AOT. Native and interpreter must now agree,
//! including out-of-bounds reads returning 0.
use easy_lang_ir::{BinOp, FnBuilder, ProgramBuilder, VecOp};

fn build() -> easy_lang_ir::Program {
    let mut f = FnBuilder::new("main", &[]);
    let v = f.vec_op(VecOp::New, &[]);
    for x in [3i64, 14, 25] {
        let r = f.const_i64(x);
        let _ = f.vec_op(VecOp::Push, &[v, r]);
    }
    let n = f.vec_op(VecOp::Len, &[v]);
    f.print(n); // 3
    let i0 = f.const_i64(0);
    let i1 = f.const_i64(1);
    let i2 = f.const_i64(2);
    let a = f.vec_op(VecOp::Get, &[v, i0]);
    let b = f.vec_op(VecOp::Get, &[v, i1]);
    let c = f.vec_op(VecOp::Get, &[v, i2]);
    let s1 = f.bin(BinOp::Add, a, b);
    let s2 = f.bin(BinOp::Add, s1, c);
    f.print(s2); // 42
    let nine = f.const_i64(99);
    let _ = f.vec_op(VecOp::Set, &[v, i0, nine]);
    let a2 = f.vec_op(VecOp::Get, &[v, i0]);
    f.print(a2); // 99 — Set is visible
    let oob = f.const_i64(50);
    let z = f.vec_op(VecOp::Get, &[v, oob]);
    f.print(z); // 0 — out-of-bounds read
    let r = f.const_i64(0);
    f.ret(r);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    pb.build().unwrap()
}

#[test]
fn interpreter_vectors() {
    let p = build();
    let out = easy_lang_frontends::ssa::Interp::run_program(&p).expect("run");
    assert_eq!(out, vec!["3", "42", "99", "0"].iter().map(|s| s.to_string()).collect::<Vec<_>>());
}

#[test]
fn native_matches_interpreter_for_vectors() {
    let p = build();
    let it = easy_lang_frontends::ssa::Interp::run_program(&p).expect("run");
    let elf = easy_lang_frontends::ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux)
        .expect("elf");
    let path = format!("/tmp/vecop_{}.elf_", std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    let nat = String::from_utf8_lossy(&o.stdout).trim().to_string();
    assert_eq!(nat, it.join("\n"), "native vectors must match the interpreter");
}
