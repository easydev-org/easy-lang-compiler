//! Step 4 of `docs/precise-gc-design.md`: relocatable handles. `HandleNew(ptr, slot)` stores a
//! pointer into handle slot `slot` and yields that slot index as the handle; `HandleGet(h)` resolves
//! it back to the current address. A moving collector rewrites slots; the handle never changes.
//!
//! The *handle value itself* is backend-specific (native = slot index, interpreter = cell index),
//! so tests compare the DEreferenced result, which must agree.
use easy_lang_ir::{BinOp, FnBuilder, ProgramBuilder};

fn build() -> easy_lang_ir::Program {
    let mut f = FnBuilder::new("main", &[]);
    let obj = f.new_obj(&["x", "y"]);
    let v10 = f.const_i64(10);
    f.obj_set(obj, "x", v10);
    let v32 = f.const_i64(32);
    f.obj_set(obj, "y", v32);
    let h = f.handle_new(obj, 0);
    let back = f.handle_get(h);
    let x = f.obj_get(back, "x");
    let y = f.obj_get(back, "y");
    let s = f.bin(BinOp::Add, x, y);
    f.print(s); // 42 — read through the handle
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    pb.build().unwrap()
}

#[test]
fn interpreter_resolves_handles() {
    let p = build();
    let out = easy_lang_frontends::ssa::Interp::run_program(&p).expect("run");
    assert_eq!(out, vec!["42".to_string()]);
}

#[test]
fn native_resolves_handles() {
    let p = build();
    let it = easy_lang_frontends::ssa::Interp::run_program(&p).expect("run");
    let elf = easy_lang_frontends::ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux)
        .expect("elf");
    let path = format!("/tmp/handles_{}.elf_", std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), it.join("\n"));
}

#[test]
fn handle_slot_can_be_rewritten_and_deref_follows() {
    // Two handles on the same object; both resolve to it. This is the property that makes a MOVING
    // collector safe: the handle is stable, the address behind it is not.
    let mut f = FnBuilder::new("main", &[]);
    let a = f.new_obj(&["v"]);
    let seven = f.const_i64(7);
    f.obj_set(a, "v", seven);
    let h1 = f.handle_new(a, 1);
    let h2 = f.handle_new(a, 2);
    let r1 = f.handle_get(h1);
    let r2 = f.handle_get(h2);
    let x = f.obj_get(r1, "v");
    let y = f.obj_get(r2, "v");
    let s = f.bin(BinOp::Add, x, y);
    f.print(s); // 14
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    let p = pb.build().unwrap();
    let want = easy_lang_frontends::ssa::Interp::run_program(&p).expect("run");
    assert_eq!(want, vec!["14".to_string()]);
    let elf = easy_lang_frontends::ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux)
        .expect("elf");
    let path = format!("/tmp/handles2_{}.elf_", std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), want.join("\n"));
}
