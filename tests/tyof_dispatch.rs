//! Runtime type tags (`TyOf`) + multiple dispatch (`dispatch_chain`). `TyOf` was a 0-stub on the
//! native backend, so a dispatch over (int, bool) candidates always picked the first candidate.
//! Now the tag is derived from the argument register's static type and the right candidate runs.
use easy_lang_ir::{FnBuilder, ProgramBuilder, Ty};

fn build() -> easy_lang_ir::Program {
    let mut pb = ProgramBuilder::new();
    let mut a = FnBuilder::new("f_int", &[("x", Ty::I64)]);
    let xr = a.load("x").unwrap();
    a.ret(xr);
    let ai = pb.add(a.finish());
    let mut b = FnBuilder::new("f_bool", &[("x", Ty::Bool)]);
    let bv = b.const_i64(999);
    b.ret(bv);
    let bi = pb.add(b.finish());
    let mut m = FnBuilder::new("main", &[]);
    let five = m.const_i64(5);
    let t = m.ty_tag(five);
    // bool candidate first, int candidate second: a wrong tag (always 0) would pick none/first.
    let cands = vec![(vec![1u8], bi), (vec![0u8], ai)];
    let out = m.dispatch_chain(&[t], &cands, &[five]).unwrap();
    m.print(out);
    let z = m.const_i64(0);
    m.ret(z);
    pb.add(m.finish());
    pb.build().unwrap()
}

#[test]
fn interpreter_dispatches_on_tag() {
    let p = build();
    assert_eq!(easy_lang_frontends::ssa::Interp::run_program(&p).expect("run"), vec!["5".to_string()]);
}

#[test]
fn native_dispatches_on_tag() {
    let p = build();
    let it = easy_lang_frontends::ssa::Interp::run_program(&p).expect("run");
    let elf = easy_lang_frontends::ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux)
        .expect("elf");
    let path = format!("/tmp/tyof_{}.elf_", std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), it.join("\n"));
}
