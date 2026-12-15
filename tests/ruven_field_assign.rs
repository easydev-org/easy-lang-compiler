// Ruven: struct field assignment `base.field = value;`.
//
// `p.x = 5` was rejected ("expected `;`, got `=`"): the statement parser only recognised `name = e`
// (a plain variable assign). Added `Stmt::FieldAssign` — parser (`base.field = e`), ownership checker
// (mutates only a `mut` binding), and lowering (field_set on the record base, rebinding the var).
// Reads (`p.x`) already worked.
use easy_lang_frontends::{lang0002, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0002::lower_ssa(src).expect("ruven lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/ruven_fieldassign_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn field_assignment() {
    let src = "struct P { x: i64 }\nfn main() { let mut p: P = P { x: 1 }; p.x = 5; print(p.x); }";
    assert_eq!(lang0002::run(src).unwrap(), vec!["5"]);
    assert_eq!(native(src, "set"), "5");
}

#[test]
fn field_assignment_uses_old_value() {
    let src = "struct P { x: i64, y: i64 }\nfn main() { let mut p: P = P { x: 10, y: 20 }; p.x = p.x + 100; print(p.x); print(p.y); }";
    assert_eq!(lang0002::run(src).unwrap(), vec!["110", "20"]);
    assert_eq!(native(src, "add"), "110,20");
}

#[test]
fn immutable_field_assignment_rejected() {
    let src = "struct P { x: i64 }\nfn main() { let p: P = P { x: 1 }; p.x = 5; print(p.x); }";
    assert!(lang0002::lower_ssa(src).is_err(), "field assignment to an immutable binding must be rejected");
}
