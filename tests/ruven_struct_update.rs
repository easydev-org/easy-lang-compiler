// Ruven (lang0002) struct-update syntax `P { x: 9, ..base }` (Rust). Expands at parse time:
// unlisted fields are taken from `base.<field>`; listed fields override. interp==native.
use easy_lang_frontends::{lang0002, ssa, ssa_native};

fn interp(src: &str) -> String { let p = lang0002::lower_ssa(src).expect("lower"); ssa::Interp::run_program(&p).expect("run").join(",") }
fn native(src: &str, t: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering}; static N: AtomicUsize = AtomicUsize::new(0);
    let p = lang0002::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/su2_{}_{}_{}.elf", t, N.fetch_add(1, Ordering::Relaxed), std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(o.status.success());
    String::from_utf8_lossy(&o.stdout).lines().collect::<Vec<_>>().join(",")
}

const SU: &str = "struct P { x: i64, y: i64, z: i64 }\n\
fn main() {\n\
  let a: P = P { x: 1, y: 2, z: 3 };\n\
  let b: P = P { x: 9, ..a };\n\
  print(b.x); print(b.y); print(b.z);\n\
}";

#[test]
fn struct_update() {
    assert_eq!(interp(SU), "9,2,3");
    assert_eq!(native(SU, "u"), "9,2,3");
}
