//! Fixed-length tuples (`NewAgg`/`AggGet`/`AggSet`). All three were a 0-stub on the native
//! backend, so tuples worked interpreted and produced 0 under AOT. Native must match the
//! interpreter, including an out-of-bounds read (0) and the *functional* `AggSet` semantics (the
//! original tuple is unchanged).
use easy_lang_ir::{BinOp, FnBuilder, ProgramBuilder};

fn build() -> easy_lang_ir::Program {
    let mut pb = ProgramBuilder::new();
    let mut m = FnBuilder::new("main", &[]);
    let a = m.const_i64(11);
    let b = m.const_i64(31);
    let c = m.const_i64(7);
    let t = m.new_agg(&[a, b, c]);
    let i0 = m.const_i64(0);
    let i1 = m.const_i64(1);
    let i2 = m.const_i64(2);
    let x = m.agg_get(t, i0);
    let y = m.agg_get(t, i1);
    let z = m.agg_get(t, i2);
    let s1 = m.bin(BinOp::Add, x, y);
    let s2 = m.bin(BinOp::Add, s1, z);
    m.print(s2); // 49
    let oob = m.const_i64(9);
    let o = m.agg_get(t, oob);
    m.print(o); // 0
    let hundred = m.const_i64(100);
    let t2 = m.agg_set(t, i1, hundred);
    let old1 = m.agg_get(t, i1);
    m.print(old1); // 31 — t unchanged
    let new1 = m.agg_get(t2, i1);
    m.print(new1); // 100
    let r = m.const_i64(0);
    m.ret(r);
    pb.add(m.finish());
    pb.build().unwrap()
}

#[test]
fn interpreter_tuples() {
    let p = build();
    let out = easy_lang_frontends::ssa::Interp::run_program(&p).expect("run");
    assert_eq!(out, ["49", "0", "31", "100"].iter().map(|s| s.to_string()).collect::<Vec<_>>());
}

#[test]
fn native_matches_interpreter_for_tuples() {
    let p = build();
    let it = easy_lang_frontends::ssa::Interp::run_program(&p).expect("run");
    let elf = easy_lang_frontends::ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux)
        .expect("elf");
    let path = format!("/tmp/agg_{}.elf_", std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), it.join("\n"));
}
