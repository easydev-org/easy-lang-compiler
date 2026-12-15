//! Persistent maps (`MapOp` = Slate's `hash-map`/`assoc`/`get`/`count`). This family was a 0-stub
//! on the native backend. The defining property is PERSISTENCE: `assoc(m, k, v)` must return a new
//! map and leave `m` unchanged. Native must match the interpreter on build, count, get (hit and
//! miss) and persistence.
use easy_lang_ir::{FnBuilder, MapKind, ProgramBuilder};

fn build() -> easy_lang_ir::Program {
    let mut pb = ProgramBuilder::new();
    let mut m = FnBuilder::new("main", &[]);
    let k1 = m.const_i64(1);
    let v10 = m.const_i64(10);
    let k2 = m.const_i64(2);
    let v20 = m.const_i64(20);
    let m0 = m.map_op(MapKind::New, &[k1, v10, k2, v20]);
    let c0 = m.map_op(MapKind::Count, &[m0]);
    m.print(c0); // 2
    let g = m.map_op(MapKind::Get, &[m0, k2]);
    m.print(g); // 20
    let k3 = m.const_i64(3);
    let v30 = m.const_i64(30);
    let m1 = m.map_op(MapKind::Assoc, &[m0, k3, v30]);
    let c1 = m.map_op(MapKind::Count, &[m1]);
    m.print(c1); // 3
    let c0b = m.map_op(MapKind::Count, &[m0]);
    m.print(c0b); // 2 — m0 unchanged (persistence)
    let gm = m.map_op(MapKind::Get, &[m1, k3]);
    m.print(gm); // 30
    let miss = m.map_op(MapKind::Get, &[m0, k3]);
    m.print(miss); // 0 — miss on the original
    let r = m.const_i64(0);
    m.ret(r);
    pb.add(m.finish());
    pb.build().unwrap()
}

#[test]
fn interpreter_persistent_maps() {
    let p = build();
    let out = easy_lang_frontends::ssa::Interp::run_program(&p).expect("run");
    assert_eq!(out, ["2", "20", "3", "2", "30", "0"].iter().map(|s| s.to_string()).collect::<Vec<_>>());
}

#[test]
fn native_matches_interpreter_for_persistent_maps() {
    let p = build();
    let it = easy_lang_frontends::ssa::Interp::run_program(&p).expect("run");
    let elf = easy_lang_frontends::ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux)
        .expect("elf");
    let path = format!("/tmp/mapop_{}.elf_", std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), it.join("\n"));
}
