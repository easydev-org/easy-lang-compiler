// Ruven (lang0002) compound assignment (`x += e`, `-=`, `*=`, `/=`, `%=`), desugared to
// `x = x <op> e`. Kotlin had it; Rust (Ruven) didn't. interp==native.
use easy_lang_frontends::{lang0002, ssa, ssa_native};

fn interp(src: &str) -> String { let p = lang0002::lower_ssa(src).expect("lower"); ssa::Interp::run_program(&p).expect("run").join(",") }
fn native(src: &str, t: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering}; static N: AtomicUsize = AtomicUsize::new(0);
    let p = lang0002::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/ca_{}_{}_{}.elf", t, N.fetch_add(1, Ordering::Relaxed), std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(o.status.success());
    String::from_utf8_lossy(&o.stdout).lines().collect::<Vec<_>>().join(",")
}

#[test]
fn compound_assignment() {
    let src = "fn main() { let mut x: i64 = 5; x += 3; x *= 2; x -= 1; print(x); }";
    // ((5+3)*2)-1 = 15
    assert_eq!(interp(src), "15");
    assert_eq!(native(src, "c"), "15");
}
